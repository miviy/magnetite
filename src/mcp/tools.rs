//! The four tools an assistant sees, and what they do to the stores.
//!
//! Context is the scarce resource: every client sends the tool list with
//! each conversation and every result stays in the conversation. So there
//! are four tools, each covering one kind of data with an `action`, the
//! schemas carry one short line per field, and results are compact text
//! lines rather than JSON (about a third of the tokens).
//!
//! Everything here works on plain stores ([`Cx`]), never on the window, so the
//! same code runs inside the app and in the stand-alone server.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::Path;

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};
use serde_json::{json, Map, Value};

use crate::plan::Plan;
use crate::events::{Calendar, Event, EventStore, Scope};
use crate::model::{self, Id, ImageStorage, PictureSource, Priority, ReminderChoice, Settings, SortBy, Status, Subtask, Task, TaskPlace, TaskStore};
use crate::notes::format::{self, Format};
use crate::notes::images;
use crate::notes::store::{sanitize_component, NoteStore, MAX_DEPTH, MAX_EDIT_BYTES};
use crate::storage::Storage;

use super::sections::{self, Target};
use super::access;
use super::planning;
use super::pictures::{self, picture_in, Find, Picture, Pictures, FULL_SIDE};
use super::{redraw, web};

/// The stores a tool call works on, and the moment it runs at.
pub struct Cx<'a> {
    pub store: &'a mut TaskStore,
    pub events: &'a mut EventStore,
    pub notes: &'a mut NoteStore,
    /// What is planned on which day.
    pub plan: &'a mut Plan,
    /// Why the plan can't be used, when its file can't be read.
    pub plan_problem: Option<String>,
    pub settings: &'a Settings,
    /// Where finished tasks go once they are archived.
    pub storage: &'a Storage,
    pub now: NaiveDateTime,
    /// Notes whose files this call changed or created.
    pub touched: Vec<String>,
    /// Pictures to send along with the answer.
    pub pictures: Pictures,
}

/// A tool's answer: text for the assistant, and whether it is an error.
pub type Outcome = Result<String, String>;

/// Rows a listing returns unless asked for more, and at most.
const DEFAULT_ROWS: usize = 30;
const MAX_ROWS: usize = 200;
/// Lines of a note returned by one read unless asked for fewer, and the
/// characters one read returns at most.
pub(super) const READ_LINES: usize = 400;
pub(super) const READ_CHARS: usize = 40_000;
/// The largest picture file an assistant adds. The window copies it.
const MAX_ADDED: u64 = 40 * 1024 * 1024;

/// What the tool list says of one tool: every conversation of a connected
/// assistant carries this, whether it uses Magnetite or not, so it is only
/// what is needed to pick the tool and fill it in. Answers and errors say
/// the rest. A field no schema has is refused by `Args::new`, so the
/// schemas don't spend words on that.
struct Described {
    name: &'static str,
    title: &'static str,
    /// What it holds, then what is worth saying about some actions.
    about: &'static str,
    notes: &'static [(&'static str, &'static str)],
    actions: &'static [&'static str],
}

/// Points to `help` for the fields in [`UNLISTED`], which no schema has.
const MANY: &str = "help: more fields, several at once.";
const HISTORY: &str = "history: the trash too.";
#[cfg(test)]
const UNLISTED: &[&str] = &["group", "tag", "rename", "color", "remove", "visible", "kind", "pin", "star", "trash", "merge", "important", "estimate", "hide_until", "note", "until", "alert", "url", "plan", "minutes", "between", "urgent", "snooze", "order", "after", "sort", "archived", "timer", "sessions", "column"];

const DESCRIBED: [Described; 3] = [
    Described {
        name: "tasks",
        title: "Tasks",
        about: "The user's to-dos and deadlines.",
        notes: &[("organize", "organize: lists, folders, tags."), ("history", HISTORY), ("help", MANY)],
        actions: access::TASK_ACTIONS,
    },
    Described {
        name: "notes",
        title: "Notes",
        about: "The user's notes, by path; folders end in /.",
        notes: &[
            ("search", "search: all words, or \"a phrase\"."),
            ("read", "read: offset, limit in lines; pictures=false."),
            ("write", "write replaces all; needs version from read."),
            ("edit", "edit: unique find, replace."),
            ("add_picture", "add_picture: file (path, https) into path after find; text describes it."),
            ("draw", "draw: a diagram, or change one in file; no text: how."),
            ("move", "move to `to`: links follow."),
            ("organize", "organize: folders, pins, stars."),
            ("history", HISTORY),
            ("help", MANY),
        ],
        actions: access::NOTE_ACTIONS,
    },
    Described {
        name: "calendar",
        title: "Calendar",
        about: "The user's events.",
        notes: &[
            ("list", "list: query alone looks at every date."),
            ("free", "free: gaps between events."),
            ("update", "update without date changes a whole repeat."),
            ("delete", "delete a repeat: date or series=true."),
            ("history", HISTORY),
            ("help", MANY),
        ],
        actions: access::EVENT_ACTIONS,
    },
];

/// Most items of one call.
const MAX_ITEMS: usize = 100;
/// Most text of a look at several, in bytes: more than an assistant takes in.
pub(super) const MOST_TEXT: usize = 100_000;

/// The schema of every field a tool takes.
fn field_schemas(tool: &str) -> Value {
    match tool {
        "tasks" => json!({
            "id": {"type": "integer"},
            "title": {"type": "string"},
            "due": {"type": "string", "description": "YYYY-MM-DD HH:MM or fri 5pm; \"\" clears. list: day, from..to, overdue, none"},
            "status": {"enum": ["todo", "doing", "waiting", "done"]},
            "priority": {"enum": ["none", "low", "medium", "high"]},
            "list": {"type": "string", "description": "List or List/Folder"},
            "folder": {"type": "string"},
            "tags": {"type": "array", "items": {"type": "string"}, "description": "Replaces"},
            "notes": {"type": "string", "description": "Replaces"},
            "subtasks": {"type": "array", "items": {"type": "string"}, "description": "Replaces; \"[x] \" = done"},
            "repeat": {"type": "string", "description": "every 2 weeks; \"\" stops"},
            "remind": {"type": "string", "description": "30m (before due), at 4pm, auto, \"\" = none"},
            "items": {"type": "array", "items": {}},
            "query": {"type": "string"},
            "show": {"enum": ["open", "done", "all"]},
            "limit": {"type": "integer"},
            "offset": {"type": "integer"}
        }),
        "notes" => json!({
            "path": {"type": "string", "description": "School/Essay.md, unique name or Essay#Heading"},
            "to": {"type": "string"},
            "text": {"type": "string"},
            "find": {"type": "string"},
            "replace": {"type": "string"},
            "version": {"type": "string"},
            "pictures": {"type": "boolean"},
            "file": {"type": "string"},
            "items": {"type": "array", "items": {}},
            "query": {"type": "string"},
            "offset": {"type": "integer"},
            "limit": {"type": "integer"}
        }),
        _ => json!({
            "id": {"type": "integer"},
            "title": {"type": "string"},
            "start": {"type": "string", "description": "YYYY-MM-DD HH:MM or fri 5pm; no time = all day"},
            "end": {"type": "string", "description": "Time; all day: last day"},
            "calendar": {"type": "string"},
            "location": {"type": "string"},
            "notes": {"type": "string"},
            "repeat": {"type": "string", "description": "every 2 weeks; \"\" stops"},
            "from": {"type": "string"},
            "days": {"type": "integer", "description": "7 (default) to 42"},
            "date": {"type": "string"},
            "series": {"type": "boolean"},
            "items": {"type": "array", "items": {}},
            "query": {"type": "string"}
        }),
    }
}

/// The tool list, as `tools/list` returns it: what the user lets assistants
/// do, and nothing about the rest but its name.
pub fn list(s: &model::McpSettings) -> Value {
    let mut tools = Vec::new();
    if access::check(s, "agenda", &json!({})).is_ok() {
        tools.push(json!({
            "name": "agenda",
            "title": "Agenda",
            "description": "The user's overdue tasks, and each day's events, deadlines and free time.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "days": {"type": "integer", "description": "1 (default) to 14"},
                    "offset": {"type": "integer"},
                    "view": {"type": "string"}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }));
    }
    for tool in &DESCRIBED {
        let (mut on, mut off, mut waiting) = (Vec::new(), Vec::new(), Vec::new());
        for action in tool.actions {
            match access::check(s, tool.name, &json!({"action": action})) {
                Ok(()) => on.push(*action),
                Err(access::Refused::NoFolders) => waiting.push(*action),
                Err(_) => off.push(*action),
            }
        }
        if on.is_empty() {
            continue;
        }
        let mut description = tool.about.to_owned();
        for (_, note) in tool.notes.iter().filter(|(action, _)| on.contains(action)) {
            description.push(' ');
            description.push_str(note);
        }
        if !off.is_empty() {
            description.push_str(&format!(" Turned off by the user: {}.", off.join(", ")));
        }
        if !waiting.is_empty() {
            description.push_str(&format!(" Once the user picks a picture folder: {}.", waiting.join(", ")));
        }
        let mut fields = field_schemas(tool.name);
        if let Some(fields) = fields.as_object_mut() {
            fields.retain(|field, _| {
                field == "items"
                    || on.iter().any(|action| {
                        write_fields(tool.name, action).or(read_fields(tool.name, action)).is_some_and(|takes| takes.contains(&field.as_str()))
                    })
            });
            fields.insert("action".into(), json!({"enum": on}));
        }
        // Without these two, a client takes a tool for one that can destroy.
        let web = tool.name == "notes" && s.pictures_from == PictureSource::Anywhere && on.contains(&"add_picture");
        let mut hints = json!({"openWorldHint": web});
        if on.iter().all(|action| write_fields(tool.name, action).is_none()) {
            hints["readOnlyHint"] = true.into();
        } else if on.iter().all(|action| write_fields(tool.name, action).is_none() || matches!(*action, "add" | "create" | "append" | "add_picture" | "draw" | "organize" | "archive" | "focus" | "restore")) {
            hints["destructiveHint"] = false.into();
        }
        tools.push(json!({
            "name": tool.name,
            "title": tool.title,
            "description": description,
            "inputSchema": {"type": "object", "properties": fields, "required": ["action"]},
            "annotations": hints
        }));
    }
    Value::Array(tools)
}

/// Each write accepts only its own fields. A misplaced filter on a delete
/// must never silently broaden it (e.g. calendar "from" instead of "date").
fn write_fields(tool: &str, action: &str) -> Option<&'static [&'static str]> {
    Some(match (tool, action) {
        ("tasks", "add") => &["title", "due", "status", "priority", "list", "folder", "tags", "notes", "subtasks", "repeat", "remind", "important", "urgent", "estimate", "hide_until", "note", "plan"],
        ("tasks", "update") => &[
            "id", "title", "due", "status", "priority", "list", "folder", "tags", "notes", "subtasks", "merge", "repeat", "remind", "snooze", "important", "urgent", "estimate",
            "hide_until", "note", "plan",
        ],
        ("tasks", "delete") => &["id"],
        ("tasks", "organize") => &["list", "folder", "group", "tag", "rename", "color", "remove", "order", "after", "sort"],
        ("tasks", "archive") => &["id", "list", "folder", "show"],
        ("tasks", "focus") => &["timer", "id", "minutes", "sessions"],
        ("tasks" | "calendar", "restore") => &["trash", "id", "version", "archived"],
        ("notes", "restore") => &["trash", "path", "version"],
        ("calendar", "add") => &["title", "start", "end", "calendar", "location", "notes", "repeat", "until", "alert", "url"],
        ("calendar", "update") => &["id", "date", "title", "start", "end", "calendar", "location", "notes", "repeat", "until", "alert", "url"],
        ("calendar", "delete") => &["id", "date", "series"],
        ("calendar", "organize") => &["calendar", "rename", "color", "visible", "remove", "order", "after"],
        ("calendar", "archive") => &["id", "calendar"],
        ("notes", "create" | "append") => &["path", "text"],
        ("notes", "add_picture") => &["path", "file", "find", "text", MADE],
        ("notes", "draw") => &["path", "file", "version", "find", "text", MADE],
        ("notes", "write") => &["path", "text", "version"],
        ("notes", "edit") => &["path", "find", "replace"],
        ("notes", "link") => &["path", "to", "find"],
        ("notes", "move") => &["path", "to"],
        ("notes", "delete") => &["path"],
        ("notes", "organize") => &["path", "kind", "pin", "star"],
        _ => return None,
    })
}

/// The fields each look accepts: a filter that does nothing would pass off
/// everything as what was asked for.
fn read_fields(tool: &str, action: &str) -> Option<&'static [&'static str]> {
    Some(match (tool, action) {
        ("tasks", "list") => &["query", "show", "status", "priority", "due", "list", "folder", "tags", "important", "urgent", "sort", "plan", "limit", "offset"],
        ("tasks", "get") => &["id"],
        ("tasks", "lists") | (_, "help") => &[],
        ("calendar", "list") => &["query", "from", "days", "calendar"],
        ("tasks" | "calendar", "history") => &["id", "version", "archived", "query", "limit", "offset"],
        ("notes", "history") => &["path", "version", "query", "limit", "offset", "column"],
        ("calendar", "free") => &["from", "days", "minutes", "between"],
        ("notes", "list" | "search") => &["path", "query", "limit", "offset"],
        ("notes", "read") => &["path", "offset", "limit", "column", "pictures"],
        ("notes", "links" | "outline") => &["path"],
        ("notes", "find_pictures") => &["path", "query", "limit", "offset"],
        _ => return None,
    })
}

/// Validate before saving an open note or taking a rollback snapshot.
/// Returns whether the call writes.
pub(super) fn check_write(tool: &str, args: &Value) -> Result<bool, String> {
    if let Some(items) = items(tool, args)? {
        let mut writes = false;
        for (i, item) in items.iter().enumerate() {
            writes = check_write(tool, item).map_err(|e| format!("Item {}: {e}", i + 1))?;
        }
        return Ok(writes);
    }
    let Some(action) = args.get("action").and_then(Value::as_str) else { return Ok(false) };
    let (fields, writes) = match (write_fields(tool, action), read_fields(tool, action)) {
        (Some(fields), _) => (fields, true),
        (None, Some(fields)) => (fields, false),
        (None, None) => return Ok(false),
    };
    let map = args.as_object().ok_or("Arguments must be an object")?;
    let known = match tool { "tasks" => TASK_FIELDS, "calendar" => EVENT_FIELDS, _ => NOTE_FIELDS };
    let a = Args::new(map, known)?;
    for (key, value) in map {
        // Some clients send every field, null where they mean none. Harmless in a look.
        if key != "action" && !fields.contains(&key.as_str()) && (writes || !value.is_null()) {
            let fields = if fields.is_empty() { "none".to_owned() } else { fields.join(", ") };
            return Err(format!("{key} doesn't apply to {tool} {action}. Fields: {fields}"));
        }
    }
    if !writes {
        return Ok(false);
    }
    if tool == "calendar" && map.contains_key("date") {
        a.need_str("date")?;
    }
    if action == "edit" {
        a.need_str("replace")?;
    }
    // Without `timer`, only how it stands.
    Ok(action != "focus" || a.str("timer")?.is_some())
}

/// The calls that `items` asks for: the call's action for each, with the
/// fields beside `items` where the item doesn't say otherwise. An item that is
/// only a number or a text is an id, or what the action names things by.
pub(super) fn items(tool: &str, args: &Value) -> Result<Option<Vec<Value>>, String> {
    let Some(map) = args.as_object().filter(|m| m.get("items").is_some_and(|i| !i.is_null())) else { return Ok(None) };
    let action = map.get("action").and_then(Value::as_str).unwrap_or_default();
    if tool == "agenda" || write_fields(tool, action).or(read_fields(tool, action)).is_none() {
        return Ok(None); // Refused for what it is.
    }
    let list = map["items"].as_array().ok_or("items must be a list")?;
    if list.is_empty() || list.len() > MAX_ITEMS {
        return Err(format!("items must hold 1 to {MAX_ITEMS} things"));
    }
    let named = match (tool, action) {
        (_, "restore") => "trash",
        ("notes", _) => "path",
        ("tasks", "organize") => "list",
        ("tasks", "archive") => "list",
        (_, "organize" | "archive") => "calendar",
        (_, "add") => "title",
        _ => "id",
    };
    let mut out = Vec::with_capacity(list.len());
    for (i, item) in list.iter().enumerate() {
        let mut call = map.clone();
        call.remove("items");
        match item {
            Value::Object(own) => {
                if let Some(bad) = ["action", "items"].iter().find(|k| own.contains_key(**k)) {
                    return Err(format!("Item {}: {bad} belongs beside items, not in one", i + 1));
                }
                call.extend(own.clone());
            }
            Value::String(_) | Value::Number(_) => {
                let named = if action == "archive" && item.is_number() { "id" } else { named };
                call.insert(named.into(), item.clone());
            }
            _ => return Err(format!("Item {} must be an object, an id or a text", i + 1)),
        }
        out.push(Value::Object(call));
    }
    Ok(Some(out))
}

/// Run one tool call.
pub fn call(cx: &mut Cx, tool: &str, args: &Value) -> Outcome {
    let empty = Map::new();
    let map = match args {
        Value::Object(m) => m,
        Value::Null => &empty,
        _ => return Err("Arguments must be an object".into()),
    };
    // Only what the user allows in Settings > MCP, whichever way the call came.
    access::check(&cx.settings.mcp, tool, args).map_err(|r| r.message())?;
    // A call that fails part way changes nothing: in the window the stores
    // are live, so put back what it touched.
    let writes = check_write(tool, args)?;
    let tasks_before = (writes && tool == "tasks").then(|| cx.store.clone());
    let plan_before = (writes && tool == "tasks").then(|| cx.plan.clone());
    let events_before = (writes && tool == "calendar").then(|| cx.events.clone());
    let several = items(tool, args)?;
    let named_note = |call: &Value| call.get("note").is_some_and(|n| !n.is_null());
    if tool == "tasks" && writes && cx.settings.mcp.notes_read && several.as_deref().map_or(named_note(args), |all| all.iter().any(named_note)) {
        // With the window closed nothing has listed them yet.
        cx.notes.scan();
    }
    let outcome = match several {
        // The server makes a call of each (`bridge::run_items`), since a
        // change to a file can't be taken back with the others.
        Some(_) if tool == "notes" => Err("items isn't known there".into()),
        Some(items) => all_or_none(cx, tool, &items, writes),
        None => run(cx, tool, map),
    };
    if outcome.is_err() {
        if let Some(before) = tasks_before {
            *cx.store = before;
        }
        if let Some(before) = plan_before {
            *cx.plan = before;
        }
        if let Some(before) = events_before {
            *cx.events = before;
        }
    }
    outcome
}

fn run(cx: &mut Cx, tool: &str, map: &Map<String, Value>) -> Outcome {
    match tool {
        "agenda" => Args::new(map, &["days", "offset", "view"]).and_then(|a| agenda(cx, &a)),
        _ if map.get("action").and_then(Value::as_str) == Some("help") => {
            let mut out = super::help::of(tool);
            if tool == "calendar" {
                out.push_str("The calendars: ");
                out.push_str(&cx.events.calendars_sorted().iter().map(|c| {
                    let more = if c.read_only() { " (subscribed, read-only)" } else if c.visible { "" } else { " (hidden)" };
                    format!("{}{more}", c.name)
                }).collect::<Vec<_>>().join(", "));
                out.push('\n');
            }
            Ok(out)
        }
        "tasks" => Args::new(map, TASK_FIELDS).and_then(|a| tasks(cx, &a)),
        "notes" => Args::new(map, NOTE_FIELDS).and_then(|a| notes(cx, &a)),
        "calendar" => Args::new(map, EVENT_FIELDS).and_then(|a| calendar(cx, &a)),
        _ => Err(format!("Unknown tool {tool}")),
    }
}

/// Every item, or an error: the caller then puts the stores back.
fn all_or_none(cx: &mut Cx, tool: &str, items: &[Value], writes: bool) -> Outcome {
    let mut said: Vec<String> = Vec::with_capacity(items.len());
    let mut size = 0;
    for (i, item) in items.iter().enumerate() {
        if !writes && size > MOST_TEXT {
            said.push(format!("(Items {} to {} didn't fit: read them in another call)", i + 1, items.len()));
            break;
        }
        let one = item.as_object().ok_or("items must hold objects")?;
        let none = if writes { ". Nothing was changed" } else { "" };
        said.push(run(cx, tool, one).map_err(|e| format!("Item {}: {e}{none}", i + 1))?.trim_end().to_owned());
        size += said[i].len();
    }
    if !writes || said.len() == 1 {
        return Ok(said.join("\n\n"));
    }
    // The window shows this line to the user.
    let organized = items[0].get("action").and_then(Value::as_str) == Some("organize");
    let verb = if organized { "Organized" } else { said[0].split(' ').next().unwrap_or("Changed") };
    let what = match tool {
        _ if organized => "things",
        "tasks" => "tasks",
        _ => "events",
    };
    Ok(format!("{verb} {} {what}:\n{}", said.len(), said.join("\n")))
}

pub(super) const TASK_FIELDS: &[&str] = &[
    "action", "items", "plan", "merge", "important", "estimate", "hide_until", "note", "id", "title", "due", "status", "priority", "list", "folder", "tags", "notes", "subtasks", "repeat", "remind", "query", "show",
    "limit", "offset", "group", "tag", "rename", "color", "remove", "trash", "version", "urgent", "snooze", "order", "after", "sort", "archived", "timer", "minutes", "sessions",
];
pub(super) const NOTE_FIELDS: &[&str] = &["action", "items", "path", "to", "text", "find", "replace", "version", "query", "offset", "limit", "column", "pictures", "file", "kind", "pin", "star", "trash", MADE];
/// What the server made ready for the window (`bridge::ready`), which an
/// assistant can't send: the finished picture of a `draw`, in hex, or the
/// file that a downloaded picture is in.
pub(super) const MADE: &str = "made";
pub(super) const EVENT_FIELDS: &[&str] =
    &["action", "items", "minutes", "between", "until", "alert", "url", "id", "title", "start", "end", "calendar", "location", "notes", "repeat", "from", "days", "date", "series", "query", "rename", "color", "visible", "remove", "trash", "version", "limit", "offset", "order", "after", "archived"];

// ---------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------

/// Typed access to a call's arguments. Unknown names are refused, so a
/// misspelt field is reported instead of silently doing nothing.
pub(super) struct Args<'a>(&'a Map<String, Value>);

impl<'a> Args<'a> {
    pub(super) fn new(map: &'a Map<String, Value>, known: &[&str]) -> Result<Self, String> {
        if let Some(bad) = map.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(format!("Unknown field \u{201c}{bad}\u{201d}. Fields: {}", known.join(", ")));
        }
        Ok(Self(map))
    }

    pub(super) fn bool(&self, key: &str) -> Result<Option<bool>, String> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            _ => Err(format!("{key} must be true or false")),
        }
    }

    pub(super) fn str(&self, key: &str) -> Result<Option<&'a str>, String> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(format!("{key} must be a string")),
        }
    }

    pub(super) fn need_str(&self, key: &str) -> Result<&'a str, String> {
        self.str(key)?.ok_or_else(|| format!("{key} is required"))
    }

    pub(super) fn int(&self, key: &str) -> Result<Option<i64>, String> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            // Some clients send numbers as strings.
            Some(Value::String(s)) => s.trim().parse().map(Some).map_err(|_| format!("{key} must be a whole number")),
            Some(v) => v.as_i64().map(Some).ok_or_else(|| format!("{key} must be a whole number")),
        }
    }

    pub(super) fn id(&self) -> Result<Id, String> {
        let id = self.int("id")?.ok_or("id is required")?;
        Id::try_from(id).map_err(|_| "id must be positive".to_string())
    }

    pub(super) fn count(&self, key: &str, default: usize, max: usize) -> Result<usize, String> {
        Ok(self.int(key)?.map_or(default, |n| n.clamp(0, max as i64) as usize))
    }

    /// A page size: at least one row, so "more" always moves on.
    pub(super) fn limit(&self, default: usize, max: usize) -> Result<usize, String> {
        Ok(self.count("limit", default, max)?.max(1))
    }

    pub(super) fn strs(&self, key: &str) -> Result<Option<Vec<String>>, String> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("{key} must be a list of strings")))
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            // A single string for a one-item list.
            Some(Value::String(s)) => Ok(Some(vec![s.clone()])),
            Some(_) => Err(format!("{key} must be a list of strings")),
        }
    }

    /// Names and ids, as texts.
    pub(super) fn names(&self, key: &str) -> Result<Option<Vec<String>>, String> {
        let name = |v: &Value| match v {
            Value::String(s) if !s.trim().is_empty() => Ok(s.trim().to_owned()),
            Value::Number(n) => Ok(n.to_string()),
            _ => Err(format!("{key} takes names or ids")),
        };
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(all)) => all.iter().map(name).collect::<Result<_, _>>().map(Some),
            Some(one) => name(one).map(|n| Some(vec![n])),
        }
    }

    pub(super) fn action(&self, actions: &[&str]) -> Result<&'a str, String> {
        let action = self.need_str("action")?;
        if actions.contains(&action) {
            Ok(action)
        } else {
            Err(format!("Unknown action \u{201c}{action}\u{201d}. Actions: {}", actions.join(", ")))
        }
    }
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// A date with an optional time: ISO forms first (what assistants write),
/// then everything the quick-add bar understands ("fri 5pm", "tomorrow").
pub(super) fn when(text: &str, cx: &Cx) -> Result<(NaiveDate, Option<NaiveTime>), String> {
    let t = text.trim();
    let (d, time) = read_when(t, cx)?;
    // Far-off years would overflow the date arithmetic that follows.
    if !(1000..=9999).contains(&d.year()) {
        return Err(format!("{} is out of range; use a year from 1000 to 9999", day(d)));
    }
    Ok((d, time))
}

fn read_when(t: &str, cx: &Cx) -> Result<(NaiveDate, Option<NaiveTime>), String> {
    if let Ok(d) = NaiveDate::parse_from_str(t, "%Y-%m-%d") {
        return Ok((d, None));
    }
    for f in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(t, f) {
            return Ok((dt.date(), Some(trim_seconds(dt.time()))));
        }
    }
    // Only a date: "fri #home" or "every week" here would lose the rest.
    let only_date = |p: &crate::quickadd::Parsed| {
        p.tags.is_empty() && p.list.is_none() && p.priority.is_none() && !p.important && p.recurrence.is_none()
            && p.start.is_none() && p.reminder.is_none() && p.reminder_offset_min.is_none() && p.estimate_min.is_none()
    };
    match phrase(t, cx).filter(only_date).and_then(|p| p.due.map(|d| (d, p.due_time))) {
        Some(found) => Ok(found),
        None => Err(format!("Couldn't read the date \u{201c}{t}\u{201d}; use YYYY-MM-DD or YYYY-MM-DD HH:MM")),
    }
}

/// Parse `text` as the quick-add bar would, if all of it is understood.
/// The bar keeps a line it can't find a title in as the title, so a
/// stand-in title goes first and must be all that is left.
fn phrase(text: &str, cx: &Cx) -> Option<crate::quickadd::Parsed> {
    let p = crate::quickadd::parse_exact(&format!("x {text}"), cx.now, cx.settings.week_starts_monday);
    (p.title == "x").then_some(p)
}

fn trim_seconds(t: NaiveTime) -> NaiveTime {
    use chrono::Timelike;
    t.with_second(0).and_then(|t| t.with_nanosecond(0)).unwrap_or(t)
}

/// A time of day alone ("17:00", "5pm"), for an event's end.
fn time_only(text: &str, cx: &Cx) -> Option<NaiveTime> {
    let t = text.trim();
    if let Ok(time) = NaiveTime::parse_from_str(t, "%H:%M") {
        return Some(time);
    }
    if t.contains('-') || t.contains('/') {
        return None;
    }
    phrase(&format!("at {t}"), cx)?.due_time
}

fn repeat_rule(text: &str, cx: &Cx) -> Result<Option<model::Recurrence>, String> {
    let t = text.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let words = if t.starts_with("every") || t.starts_with("each") || t.contains("day") { t.to_owned() } else { format!("every {t}") };
    // "every 15th" also names a day, which only the due date can hold.
    match phrase(&words, cx).filter(|p| p.month_day.is_none()).and_then(|p| p.recurrence) {
        Some(rule) => Ok(Some(rule)),
        None => Err(format!("Couldn't read the repeat \u{201c}{t}\u{201d}; try every week, every 2 days, weekdays")),
    }
}

pub(super) fn day(d: NaiveDate) -> String {
    d.format("%a %Y-%m-%d").to_string()
}

pub(super) fn hm(t: NaiveTime) -> String {
    t.format("%H:%M").to_string()
}

pub(super) fn clears(text: &str) -> bool {
    let t = text.trim();
    t.is_empty() || t.eq_ignore_ascii_case("none")
}

// ---------------------------------------------------------------------------
// Agenda
// ---------------------------------------------------------------------------

/// Fingerprint exactly the visible schedule, including section boundaries
/// but excluding the ticking clock. No snapshot to keep between processes.
struct AgendaPage {
    offset: usize,
    total: usize,
    view: DefaultHasher,
}

impl AgendaPage {
    fn section(&mut self, out: &mut String, heading: &str, rows: impl Iterator<Item = String>) {
        heading.hash(&mut self.view);
        let mut shown = false;
        for row in rows {
            row.hash(&mut self.view);
            if (self.offset..self.offset + MAX_ROWS).contains(&self.total) {
                if !shown {
                    out.push_str(heading);
                    out.push_str(":\n");
                    shown = true;
                }
                out.push_str(&row);
                out.push('\n');
            }
            self.total += 1;
        }
        self.total.hash(&mut self.view);
    }
}

pub(super) const PARTIAL_AGENDA: &str = "Partial agenda";

fn agenda(cx: &mut Cx, a: &Args) -> Outcome {
    let days = a.count("days", 1, 14)?.max(1);
    let today = cx.now.date();
    let mut out = format!("Now: {} {}\n", day(today), hm(cx.now.time()));
    let last = today + Duration::days(days as i64 - 1);
    // Only what Settings > MCP lets the assistant see (access::check lets
    // the agenda run when either is allowed).
    let (see_tasks, see_events) = (cx.settings.mcp.tasks_read, cx.settings.mcp.calendar_read);
    if !see_tasks {
        out.push_str("(Tasks aren't shared with assistants.)\n");
    }
    if !see_events {
        out.push_str("(The calendar isn't shared with assistants.)\n");
    }

    let open: Vec<&Task> = if see_tasks {
        cx.store.tasks.iter().filter(|t| !t.is_done() && t.start.is_none_or(|s| s <= last)).collect()
    } else {
        Vec::new()
    };
    // Past their deadline, today's 17:00 at 18:00 included.
    let mut overdue: Vec<&Task> = open.iter().copied().filter(|t| t.is_overdue(cx.now)).collect();
    sort_open(&mut overdue);
    let offset = a.count("offset", 0, usize::MAX >> 1)?;
    let mut page = AgendaPage { offset, total: 0, view: DefaultHasher::new() };
    (today, days, see_tasks, see_events).hash(&mut page.view);
    page.section(&mut out, "Overdue", overdue.iter().map(|t| format!("- task {}", task_line(cx, t, true))));

    if see_tasks {
        let left = cx.plan.carried(today, cx.store);
        let left = left.iter().filter_map(|(_, id)| cx.store.task(*id)).filter(|t| !t.is_overdue(cx.now) && t.due.is_none_or(|d| d > last));
        page.section(&mut out, "Planned earlier, not done", left.map(|t| format!("- task {}", task_line(cx, t, true))));
    }
    let occurrences = if see_events { occurrences(cx.events, today, days, |_| true) } else { Vec::new() };
    for i in 0..days {
        let d = today + Duration::days(i as i64);
        let mut due: Vec<&Task> = open.iter().copied().filter(|t| t.due == Some(d) && !t.is_overdue(cx.now)).collect();
        sort_open(&mut due);
        // Each day shows what starts on it and what is still going on from before.
        let day_start = d.and_time(NaiveTime::MIN);
        let events: Vec<_> =
            occurrences.iter().filter(|(e, s)| s.date() == d || (*s < day_start && *s + e.duration() > day_start)).collect();
        // Meant for that day though due on another.
        let planned: Vec<&Task> = if see_tasks {
            let there = |e: &crate::plan::Entry| cx.store.task(e.task).filter(|t| !crate::plan::is_done(e, t) && t.due != Some(d) && !t.is_overdue(cx.now));
            cx.plan.day(d).iter().filter_map(there).collect()
        } else {
            Vec::new()
        };
        let count = events.len() + due.len() + planned.len();
        if count == 0 && offset == 0 {
            out.push_str(&format!("{}:\n- nothing scheduled\n", day(d)));
        }
        let rows = events.into_iter().map(|(e, start)| format!("- event {}", event_line(cx.events, e, *start, start.date() < d)))
            .chain(due.into_iter().map(|t| format!("- task {}", task_line(cx, t, false))))
            .chain(planned.into_iter().map(|t| format!("- planned task {}", task_line(cx, t, true))));
        page.section(&mut out, &day(d), rows);
    }

    // Earlier deadlines were already covered by the overdue and daily sections.
    let mut doing: Vec<&Task> =
        open.iter().copied().filter(|t| t.status == Status::Doing && t.due.is_none_or(|d| d > last)).collect();
    sort_open(&mut doing);
    page.section(&mut out, "In progress", doing.iter().map(|t| format!("- task {}", task_line(cx, t, true))));
    let undated = open.iter().filter(|t| t.due.is_none()).count();
    undated.hash(&mut page.view);
    let view = format!("{:016x}", page.view.finish());
    if offset > 0 && a.str("view")? != Some(view.as_str()) {
        return Err(format!("Agenda changed or view is missing. Restart with agenda days={days} without offset or view."));
    }
    let next = offset + MAX_ROWS;
    if page.total > next {
        let left = page.total - next;
        out.insert_str(0, &format!("{PARTIAL_AGENDA}, rows remaining {left}. Continue with agenda days={days} offset={next} view={view}\n"));
    } else if offset > 0 && offset >= page.total {
        out.push_str("(End of agenda)\n");
    }
    if see_tasks {
        out.push_str(&planning::unread(cx));
    }
    if undated > 0 {
        out.push_str(&format!("({undated} open tasks have no date: tasks list)\n"));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

fn tasks(cx: &mut Cx, a: &Args) -> Outcome {
    match a.action(access::TASK_ACTIONS)? {
        "list" => list_tasks(cx, a),
        "organize" => super::organize::tasks(cx, a),
        "get" => {
            let id = a.id()?;
            let t = cx.store.task(id).ok_or_else(|| no_task(id))?;
            Ok(task_detail(cx, t))
        }
        "add" => {
            let title = model::clean_name(a.need_str("title")?, "");
            if title.is_empty() {
                return Err("title is required".into());
            }
            let to = find_place(cx.store, a, None)?.unwrap_or_else(|| TaskPlace::list(cx.store.inbox_id()));
            let mut t = Task::new(0, to.list, title);
            t.folder = to.folder;
            apply_task_fields(cx, &mut t, a)?;
            // Completion goes through the store, for its bookkeeping.
            let done = t.status == Status::Done;
            if done {
                t.status = Status::Todo;
            }
            let id = cx.store.insert_task(t);
            // Before it is done, so that the day keeps it as done there.
            planning::set(cx, a, id)?;
            if done {
                cx.store.set_status(id, Status::Done);
            }
            let t = cx.store.task(id).ok_or("The task vanished")?;
            Ok(format!("Added {}", task_line(cx, t, true)))
        }
        "update" => {
            let id = a.id()?;
            let orig = cx.store.task(id).cloned().ok_or_else(|| no_task(id))?;
            let mut t = orig.clone();
            if let Some(title) = a.str("title")? {
                t.title = model::clean_name(title, "");
                if t.title.is_empty() {
                    return Err("title can't be empty".into());
                }
            }
            let to = find_place(cx.store, a, Some(orig.place()))?;
            apply_task_fields(cx, &mut t, a)?;
            let status = t.status;
            t.status = orig.status;
            if t != orig {
                if let Some(dst) = cx.store.task_mut(id) {
                    *dst = t;
                }
            }
            if let Some(to) = to {
                cx.store.move_task(id, to);
            }
            planning::set(cx, a, id)?;
            let mut note = String::new();
            if status != orig.status && cx.store.set_status(id, status) {
                let next = cx.store.task(id).and_then(|t| t.due).map(day).unwrap_or_default();
                note = format!(" (repeats: next due {next})");
            }
            let t = cx.store.task(id).ok_or("The task vanished")?;
            Ok(format!("Updated {}{note}", task_line(cx, t, true)))
        }
        "delete" => {
            let id = a.id()?;
            let t = cx.store.delete_task(id).ok_or_else(|| no_task(id))?;
            Ok(format!("Deleted #{} {}", t.id, t.title))
        }
        _ => {
            let mut out = String::new();
            let mut counts = std::collections::HashMap::new();
            for t in cx.store.tasks.iter().filter(|t| !t.is_done()) {
                *counts.entry(TaskPlace::list(t.list)).or_insert(0usize) += 1;
                if t.folder.is_some() {
                    *counts.entry(t.place()).or_insert(0) += 1;
                }
            }
            let mut push = |l: &model::List, folder: Option<&str>| {
                let open = |folder| counts.get(&TaskPlace { list: l.id, folder }).copied().unwrap_or(0);
                let n = open(None);
                match folder {
                    Some(f) => out.push_str(&format!("{f}/{}: {n} open\n", l.name)),
                    None => out.push_str(&format!("{}: {n} open\n", l.name)),
                }
                for f in &l.folders {
                    out.push_str(&format!("- folder {}: {} open\n", f.name, open(Some(f.id))));
                }
            };
            let mut empty = Vec::new();
            for l in cx.store.lists_in(None) {
                push(l, None);
            }
            for f in cx.store.folders_sorted() {
                let lists = cx.store.lists_in(Some(f.id));
                if lists.is_empty() {
                    empty.push(f.name.as_str());
                }
                for l in lists {
                    push(l, Some(&f.name));
                }
            }
            if !empty.is_empty() {
                out.push_str(&format!("Empty groups: {}\n", empty.join(", ")));
            }
            let tags = cx.store.tags_sorted();
            if !tags.is_empty() {
                out.push_str("Tags: ");
                out.push_str(&tags.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" "));
                out.push('\n');
            }
            Ok(out)
        }
    }
}

pub(super) fn no_task(id: Id) -> String {
    format!("No task #{id}")
}

fn find_list(store: &TaskStore, name: &str) -> Result<Id, String> {
    crate::quickadd::match_list(store, name).ok_or_else(|| {
        let names: Vec<&str> = store.lists.iter().map(|l| l.name.as_str()).collect();
        format!("No list \u{201c}{}\u{201d}. Lists: {}. organize makes new ones", name.trim(), names.join(", "))
    })
}

/// Where `list` and `folder` put a task, if either is given: a list (or
/// "List/Folder"), and a folder of that list or of the one the task is in
/// (`now`). Naming only the list a task is in already leaves its folder.
pub(super) fn find_place(store: &TaskStore, a: &Args, now: Option<TaskPlace>) -> Result<Option<TaskPlace>, String> {
    let mut to = match a.str("list")? {
        Some(name) => match crate::quickadd::match_place(store, name) {
            Some(to) => Some(now.filter(|n| to.folder.is_none() && n.list == to.list).unwrap_or(to)),
            None => Some(TaskPlace::list(find_list(store, name)?)),
        },
        None => None,
    };
    if let Some(name) = a.str("folder")? {
        let list = to.or(now).ok_or("folder needs a list")?.list;
        // "none" could be a folder's name.
        let folder = if name.trim().is_empty() { None } else { Some(find_folder(store, list, name)?) };
        to = Some(TaskPlace { list, folder });
    }
    Ok(to)
}

fn find_folder(store: &TaskStore, list: Id, name: &str) -> Result<Id, String> {
    let l = store.list(list).ok_or("No such list")?;
    crate::quickadd::match_task_folder(l, name).ok_or_else(|| {
        let names: Vec<&str> = l.folders.iter().map(|f| f.name.as_str()).collect();
        let names = if names.is_empty() { "none".to_owned() } else { names.join(", ") };
        format!("No folder \u{201c}{}\u{201d} in {}. Folders: {names}", name.trim(), l.name)
    })
}

/// Fields shared by add and update. Status is set on `t` and applied by the
/// caller, through the store, so completion bookkeeping happens.
fn apply_task_fields(cx: &Cx, t: &mut Task, a: &Args) -> Result<(), String> {
    if let Some(due) = a.str("due")? {
        if clears(due) {
            crate::views::calendar::unschedule(t);
        } else {
            let (d, time) = when(due, cx)?;
            let (before, had_time, reminder, fired) = (t.due_datetime(), t.due_time.is_some(), t.reminder, t.reminder_fired);
            // As the app moves a task: a reminder keeps its distance to the due date…
            crate::views::calendar::change_due(t, d);
            t.due_time = time;
            if t.due_datetime() != before {
                t.snoozed_until = None;
            }
            // …and to the due time, when it had one and still has.
            if let (Some(before), Some(after), Some(rem), true) = (before, t.due_datetime(), reminder, had_time && time.is_some()) {
                t.reminder = rem.checked_add_signed(after - before).or(Some(rem));
                t.reminder_fired = fired && t.reminder.is_some_and(|r| r <= cx.now);
            }
        }
    }
    if let Some(status) = a.str("status")? {
        t.status = read_status(status)?;
    }
    if let Some(p) = a.str("priority")? {
        t.priority = read_priority(p)?;
    }
    let merge = a.bool("merge")?.unwrap_or(false);
    if merge && ["tags", "notes", "subtasks"].iter().all(|f| a.0.get(*f).is_none_or(Value::is_null)) {
        return Err("merge goes with tags, notes or subtasks".into());
    }
    if let Some(tags) = a.strs("tags")? {
        if !merge {
            t.tags.clear();
        }
        // Lowercase is what tag_eq compares, so the first spelling wins.
        let mut seen: std::collections::HashSet<String> = t.tags.iter().map(|t| t.to_lowercase()).collect();
        for tag in tags {
            if let Some(tag) = model::clean_tag(tag.as_ref()).filter(|t| seen.insert(t.to_lowercase())) {
                t.tags.push(tag);
            }
        }
    }
    if let Some(notes) = a.str("notes")? {
        t.notes = if merge && !t.notes.trim().is_empty() { format!("{}\n{notes}", t.notes.trim_end()) } else { notes.to_owned() };
    }
    if let Some(subtasks) = a.strs("subtasks")? {
        if !merge {
            t.subtasks.clear();
        }
        // Among those that were there: two new ones may have the same name.
        let before = t.subtasks.len();
        for s in &subtasks {
            let s = s.trim();
            let (mark, title) = match s.get(..4) {
                Some(p) if p.eq_ignore_ascii_case("[x] ") => (Some(true), &s[4..]),
                Some("[ ] ") => (Some(false), &s[4..]),
                _ => (None, s),
            };
            let title = title.trim();
            if title.is_empty() {
                continue;
            }
            match t.subtasks[..before].iter_mut().find(|old| old.title.trim().eq_ignore_ascii_case(title)) {
                Some(old) => old.done = mark.unwrap_or(old.done),
                None => t.subtasks.push(Subtask { title: title.to_owned(), done: mark.unwrap_or(false) }),
            }
        }
    }
    if let Some(important) = a.bool("important")? {
        t.important = important;
    }
    match a.0.get("urgent") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(urgent)) => t.urgent = Some(*urgent),
        Some(Value::String(s)) if clears(s) || s.trim().eq_ignore_ascii_case("auto") => t.urgent = None,
        _ => return Err("urgent must be true, false or \"auto\" (by its due date)".into()),
    }
    if let Some(minutes) = a.int("estimate")? {
        let most = i64::from(crate::views::detail::MAX_ESTIMATE_MIN);
        if !(0..=most).contains(&minutes) {
            return Err(format!("estimate is in minutes, from 0 (none) to {most}"));
        }
        t.estimate_min = u32::try_from(minutes).ok().filter(|m| *m > 0);
    }
    if let Some(start) = a.str("hide_until")? {
        t.start = if clears(start) { None } else { Some(when(start, cx)?.0) };
    }
    if let Some(note) = a.str("note")? {
        // Whether a note exists is for those who may read notes.
        if !cx.settings.mcp.notes_read {
            return Err("note can't be set: the user turned off reading notes".into());
        }
        t.note = if clears(note) { None } else { Some(resolve_note(cx.notes, note)?) };
    }
    if let Some(repeat) = a.str("repeat")? {
        t.recurrence = repeat_rule(repeat, cx)?;
        if t.recurrence.is_some() && t.due.is_none() {
            t.due = Some(cx.now.date());
        }
    }
    if let Some(remind) = a.str("remind")? {
        t.set_reminder(if clears(remind) {
            ReminderChoice::Never
        } else if remind.trim().eq_ignore_ascii_case("auto") {
            ReminderChoice::Automatic
        } else {
            ReminderChoice::At(reminder(remind, t, cx)?)
        });
    }
    // Last: a new due date or reminder ends a snooze.
    if let Some(until) = a.str("snooze")? {
        if clears(until) {
            t.snoozed_until = None;
            // The reminder it put off has been.
            t.reminder_fired |= t.reminder.is_some_and(|at| at <= cx.now);
        } else {
            if t.is_done() {
                return Err("A finished task has nothing to snooze".into());
            }
            let at = snooze(until, cx)?;
            // Else working it out later would end the snooze.
            crate::reminders::preview_automatic(t, cx.settings, cx.now);
            t.snoozed_until = Some(at);
            t.reminder_fired = false;
        }
    }
    Ok(())
}

/// "30m", "2 hours" or "1d" from now, or a moment to come ("tomorrow 9am").
fn snooze(text: &str, cx: &Cx) -> Result<NaiveDateTime, String> {
    let s = text.trim();
    let unread = || format!("Couldn't read \u{201c}{s}\u{201d}; snooze takes 30m, 2h, 1d or a time to come like tomorrow 9am");
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let unit = match s[split..].trim().to_lowercase().as_str() {
        "m" | "min" | "mins" | "minute" | "minutes" => 1,
        "h" | "hr" | "hrs" | "hour" | "hours" => 60,
        "d" | "day" | "days" => 24 * 60,
        "w" | "week" | "weeks" => 7 * 24 * 60,
        _ => 0,
    };
    let at = match s[..split].parse::<i64>() {
        Ok(n) if unit > 0 => cx.now.checked_add_signed(Duration::minutes(n.min(1_000_000).saturating_mul(unit))).ok_or_else(unread)?,
        _ => match when(s, cx) {
            Ok((d, time)) => d.and_time(time.unwrap_or_else(|| NaiveTime::from_hms_opt(9, 0, 0).unwrap_or(NaiveTime::MIN))),
            Err(_) => phrase(&format!("remind {s}"), cx).and_then(|p| p.reminder).ok_or_else(unread)?,
        },
    };
    if at <= cx.now {
        return Err(format!("snooze needs a time to come; {} {} is past", day(at.date()), hm(at.time())));
    }
    if at.year() > 9999 {
        return Err(unread());
    }
    Ok(at)
}

/// A way to sort tasks; `None` = as the user has it.
pub(super) fn sort_by(text: &str) -> Result<Option<SortBy>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match SortBy::ALL.into_iter().find(|s| s.label().eq_ignore_ascii_case(text) || (*s == SortBy::Due && text.eq_ignore_ascii_case("due"))) {
        Some(sort) => Ok(Some(sort)),
        None => Err("sort is manual, due, priority, title or created".into()),
    }
}

/// "30m" or "1h" before the due moment, or a moment ("at 4pm", a date).
fn reminder(text: &str, t: &Task, cx: &Cx) -> Result<NaiveDateTime, String> {
    let s = text.trim();
    if let Ok((d, time)) = when(s, cx) {
        return Ok(d.and_time(time.unwrap_or_else(|| NaiveTime::from_hms_opt(9, 0, 0).unwrap_or(NaiveTime::MIN))));
    }
    let p = phrase(&format!("remind {s}"), cx)
        .ok_or_else(|| format!("Couldn't read the reminder \u{201c}{s}\u{201d}; try 30m, at 4pm or YYYY-MM-DD HH:MM"))?;
    if let Some(at) = p.reminder {
        return when(&at.format("%Y-%m-%d").to_string(), cx).map(|_| at);
    }
    let m = p.reminder_offset_min.ok_or_else(|| format!("Couldn't read the reminder \u{201c}{s}\u{201d}"))?;
    let due = t.due.ok_or("A reminder before the due time needs a due date")?;
    let at = due.and_time(t.due_time.unwrap_or_else(|| NaiveTime::from_hms_opt(9, 0, 0).unwrap_or(NaiveTime::MIN)));
    let early = at.checked_sub_signed(Duration::minutes(i64::from(m))).ok_or("That reminder is out of range")?;
    Ok(match t.due_time {
        // As quick add: 9:00 wasn't asked for, so a passed one doesn't remind at once.
        None if due >= cx.now.date() => cx.settings.upcoming_reminder(early, cx.now),
        // Asked too late to come that early: remind when it is due.
        Some(_) if early <= cx.now && at > cx.now => at,
        _ => early,
    })
}

fn list_tasks(cx: &mut Cx, a: &Args) -> Outcome {
    if let Some(days) = a.str("plan")?.filter(|p| !p.trim().is_empty()) {
        let known = ["action", "plan", "limit", "offset"];
        if let Some((other, _)) = a.0.iter().find(|(k, v)| !known.contains(&k.as_str()) && !v.is_null()) {
            return Err(format!("plan lists the plan of a day by itself; it doesn't go with {other}"));
        }
        return planning::list(cx, days, a.limit(DEFAULT_ROWS, MAX_ROWS)?, a.count("offset", 0, usize::MAX >> 1)?);
    }
    let status = a.str("status")?.map(read_status).transpose()?;
    let show = a.str("show")?.unwrap_or(if status == Some(Status::Done) { "done" } else { "open" });
    if !matches!(show, "open" | "done" | "all") {
        return Err(format!("Unknown show {show}: open, done or all"));
    }
    if status.is_some_and(|s| (show == "open" && s == Status::Done) || (show == "done" && s != Status::Done)) {
        return Err("show and status contradict each other; give one of them".into());
    }
    let priority = a.str("priority")?.map(read_priority).transpose()?;
    let due = a.str("due")?.filter(|d| !d.trim().is_empty()).map(|d| due_filter(d, cx)).transpose()?;
    let named = a.str("list")?.map(|n| n.trim().to_lowercase());
    let loose = a.str("folder")?.is_none_or(|f| f.trim().is_empty());
    // A list archived with its tasks is no longer in the store.
    let (place, no_list) = match find_place(cx.store, a, None) {
        Ok(place) => (place, None),
        Err(e) if show != "open" && named.is_some() && loose => (None, Some(e)),
        Err(e) => return Err(e),
    };
    // Without `folder`, a list is all of it; with an empty one, its loose tasks.
    let whole = a.str("folder")?.is_none() && place.is_some_and(|p| p.folder.is_none());
    // Each as given and as it would be saved, so a tag is found by the name it
    // was added with, and older tags by the name they have.
    let tags: Vec<(String, Option<String>)> = a
        .strs("tags")?
        .unwrap_or_default()
        .iter()
        .map(|t| (t.trim().trim_start_matches('#').to_owned(), model::clean_tag(t.as_ref())))
        .collect();
    let query = a.str("query")?.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
    let (important, urgent) = (a.bool("important")?, a.bool("urgent")?);
    let sort = a.str("sort")?.map(sort_by).transpose()?.flatten();
    let (limit, offset) = (a.limit(DEFAULT_ROWS, MAX_ROWS)?, a.count("offset", 0, usize::MAX >> 1)?);
    let here = |t: &Task| no_list.is_none() && place.is_none_or(|p| t.list == p.list && (whole || t.folder == p.folder));
    let wanted = |t: &Task| {
        let shown = match show {
            "open" => !t.is_done(),
            "done" => t.is_done(),
            _ => true,
        };
        shown
            && status.is_none_or(|s| t.status == s)
            && priority.is_none_or(|p| t.priority == p)
            && important.is_none_or(|i| t.is_important() == i)
            && urgent.is_none_or(|u| t.is_urgent(cx.now.date(), cx.settings.auto_urgent_days) == u)
            && due.is_none_or(|d| d.holds(t, cx.now))
            && tags.iter().all(|(raw, saved)| t.has_tag(raw) || saved.as_deref().is_some_and(|s| t.has_tag(s)))
            && query.as_deref().is_none_or(|q| t.matches(q))
    };
    // Finished tasks leave tasks.json for the archive after a while.
    let mut archived: Vec<(Task, Option<String>)> = Vec::new();
    let mut known = false;
    let mut unread = None;
    if show != "open" && status.is_none_or(|s| s == Status::Done) {
        let read = cx.storage.for_each_archived_in(|t, list| {
            // An archiving that was cut short leaves the task in both places.
            let live = || cx.store.task(t.id).is_some_and(|l| l.created == t.created);
            let there = match list {
                None => here(&t),
                Some(l) => loose && named.as_ref().is_none_or(|n| l.name.to_lowercase() == *n),
            };
            known |= there && list.is_some();
            if t.is_done() && there && wanted(&t) && !live() {
                archived.push((t, list.map(|l| l.name.clone())));
            }
        });
        unread = read.err().map(|e| format!("(Archived tasks couldn't be read: {e})\n"));
    }
    if let Some(e) = no_list.as_ref().filter(|_| !known) {
        return Err(e.clone());
    }
    let old: std::collections::HashMap<*const Task, Option<&str>> = archived.iter().map(|(t, l)| (std::ptr::from_ref(t), l.as_deref())).collect();
    let mut found: Vec<&Task> = cx.store.tasks.iter().filter(|t| here(t) && wanted(t)).chain(archived.iter().map(|(t, _)| t)).collect();
    if let Some(sort) = sort {
        crate::state::sort_tasks(&mut found, sort, &crate::state::Selection::List(0));
    } else if show == "done" {
        found.sort_by_key(|t| std::cmp::Reverse(t.completed));
    } else {
        sort_open(&mut found);
    }
    let rows = found.iter().skip(offset).take(limit).map(|t| {
        let line = task_line(cx, t, true);
        let Some(list) = old.get(&std::ptr::from_ref(*t)) else { return line };
        // Without its id, which the other actions wouldn't find.
        let line = line.split_once(' ').map_or("", |(_, rest)| rest);
        list.map_or_else(|| format!("{line} \u{b7} archived"), |l| format!("{line} \u{b7} archived with the list {l}"))
    });
    let mut out = page(found.len(), offset, "tasks", rows);
    out.push_str(&unread.unwrap_or_default());
    Ok(out)
}

/// What `due` asks of a task in a list.
#[derive(Clone, Copy)]
enum DueFilter {
    None,
    Overdue,
    Days(NaiveDate, NaiveDate),
}

impl DueFilter {
    fn holds(self, t: &Task, now: NaiveDateTime) -> bool {
        match self {
            Self::None => t.due.is_none(),
            Self::Overdue => t.is_overdue(now),
            Self::Days(from, to) => t.due.is_some_and(|d| from <= d && d <= to),
        }
    }
}

fn due_filter(text: &str, cx: &Cx) -> Result<DueFilter, String> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("none") {
        return Ok(DueFilter::None);
    }
    if t.eq_ignore_ascii_case("overdue") {
        return Ok(DueFilter::Overdue);
    }
    // A time would be dropped: the filter goes by day.
    let on = |s: &str| match when(s, cx)? {
        (d, None) => Ok(d),
        _ => Err("due in a list takes days without a time".to_string()),
    };
    let (from, to) = match t.split_once("..") {
        Some((from, to)) => (on(from)?, on(to)?),
        None => (on(t)?, on(t)?),
    };
    if to < from {
        return Err(format!("due ends before it starts: {}..{}", day(from), day(to)));
    }
    Ok(DueFilter::Days(from, to))
}

fn read_status(text: &str) -> Result<Status, String> {
    Ok(match text {
        "todo" => Status::Todo,
        "doing" => Status::Doing,
        "waiting" => Status::Waiting,
        "done" => Status::Done,
        other => return Err(format!("Unknown status {other}: todo, doing, waiting or done")),
    })
}

fn read_priority(text: &str) -> Result<Priority, String> {
    Ok(match text {
        "none" => Priority::None,
        "low" => Priority::Low,
        "medium" => Priority::Medium,
        "high" => Priority::High,
        other => return Err(format!("Unknown priority {other}: none, low, medium or high")),
    })
}

/// Due first (soonest first), then by priority and the list's own order.
fn sort_open(v: &mut [&Task]) {
    v.sort_by(|a, b| {
        a.is_done()
            .cmp(&b.is_done())
            .then_with(|| match (a.due_datetime(), b.due_datetime()) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| (a.list, a.order, a.id).cmp(&(b.list, b.order, b.id)))
    });
}

/// `#42 Pay rent · due Mon 2026-12-07 17:00 (overdue) · Bills · high · #home`
pub(super) fn task_line(cx: &Cx, t: &Task, with_date: bool) -> String {
    let mut s = format!("#{} {}", t.id, t.title);
    let mut part = |p: String| {
        s.push_str(" \u{b7} ");
        s.push_str(&p);
    };
    if t.is_done() {
        part(match t.completed {
            Some(c) => format!("done {}", c.date().format("%Y-%m-%d")),
            None => "done".into(),
        });
    } else if t.status != Status::Todo {
        part(t.status.label().to_lowercase());
    }
    match (t.due, with_date) {
        (Some(d), true) => {
            let mut due = format!("due {}", day(d));
            if let Some(time) = t.due_time {
                due.push(' ');
                due.push_str(&hm(time));
            }
            if !t.is_done() && t.is_overdue(cx.now) {
                due.push_str(" (overdue)");
            }
            part(due);
        }
        (Some(_), false) => {
            if let Some(time) = t.due_time {
                part(hm(time));
            }
        }
        _ => {}
    }
    if let Some(list) = cx.store.list(t.list) {
        part(match t.folder.and_then(|f| list.task_folder(f)) {
            // As the two fields: "List/Folder" can also name a list in a sidebar folder.
            Some(f) => format!("{} (folder {})", list.name, f.name),
            None => list.name.clone(),
        });
    }
    if let Some(planned) = cx.plan.open_day(t) {
        part(format!("planned {}", day(planned)));
    }
    if t.priority != Priority::None {
        part(t.priority.label().to_lowercase());
    }
    if t.important {
        part("important".into());
    }
    if let Some(urgent) = t.urgent {
        part(if urgent { "urgent" } else { "not urgent" }.into());
    }
    if !t.tags.is_empty() {
        part(t.tags.iter().map(|x| format!("#{x}")).collect::<Vec<_>>().join(" "));
    }
    if let Some(rule) = t.recurrence {
        part(rule.describe().to_lowercase());
    }
    if !t.subtasks.is_empty() {
        let (done, all) = t.subtask_progress();
        part(format!("{done}/{all} subtasks"));
    }
    if !t.notes.trim().is_empty() {
        part("+notes".into());
    }
    s
}

pub(super) fn task_detail(cx: &Cx, t: &Task) -> String {
    let mut s = task_line(cx, t, true);
    s.push('\n');
    if let Some(at) = t.reminder {
        let auto = if t.auto_reminder.is_some() { " (automatic)" } else { "" };
        s.push_str(&format!("remind: {} {}{auto}\n", day(at.date()), hm(at.time())));
    }
    if let Some(at) = t.snoozed_until.filter(|at| *at > cx.now) {
        s.push_str(&format!("snoozed until: {} {}\n", day(at.date()), hm(at.time())));
    }
    if t.urgent.is_none() && !t.is_done() && t.is_urgent(cx.now.date(), cx.settings.auto_urgent_days) {
        s.push_str("urgent: yes (automatic, by its due date)\n");
    }
    if t.pomodoros > 0 {
        s.push_str(&format!("focus sessions: {}\n", t.pomodoros));
    }
    if let Some(minutes) = t.estimate_min {
        s.push_str(&format!("estimate: {minutes} min\n"));
    }
    if let Some(start) = t.start {
        s.push_str(&format!("hidden until: {}\n", day(start)));
    }
    if let Some(note) = t.note.as_ref().filter(|_| cx.settings.mcp.notes_read) {
        s.push_str(&format!("linked note: {note}\n"));
    }
    for sub in &t.subtasks {
        s.push_str(&format!("- [{}] {}\n", if sub.done { "x" } else { " " }, sub.title));
    }
    if !t.notes.trim().is_empty() {
        s.push_str("notes:\n");
        s.push_str(t.notes.trim_end());
        s.push('\n');
    }
    s
}

/// A page of rows with a header that says what is left.
pub(super) fn page(total: usize, offset: usize, noun: &str, rows: impl Iterator<Item = String>) -> String {
    let rows: Vec<String> = rows.collect();
    let mut out = if total == 0 {
        format!("No {noun}\n")
    } else if rows.len() == total {
        format!("{total} {noun}:\n")
    } else {
        format!("{noun} {}-{} of {total}:\n", offset + 1, offset + rows.len())
    };
    for r in &rows {
        out.push_str(r);
        out.push('\n');
    }
    if offset + rows.len() < total {
        out.push_str(&format!("(more: offset={})\n", offset + rows.len()));
    }
    out
}

// ---------------------------------------------------------------------------
// Notes
// ---------------------------------------------------------------------------

/// Versions, or things in the trash or the archive: how many a page has, and
/// where it starts.
pub(super) fn rows(a: &Args) -> Result<(usize, usize), String> {
    Ok((a.limit(50, MAX_ROWS)?, a.count("offset", 0, usize::MAX >> 1)?))
}

/// The first line ending sets the style for inserted text in mixed files.
/// Existing bytes outside the edit are never normalized.
pub(super) fn newline(text: &str) -> &'static str {
    if text.split_once('\n').is_some_and(|(line, _)| line.ends_with('\r')) { "\r\n" } else { "\n" }
}

fn inserted(old: &str, text: &str) -> String {
    if !old.contains('\n') {
        return text.to_owned();
    }
    let lf = text.replace("\r\n", "\n");
    if newline(old) == "\r\n" { lf.replace('\n', "\r\n") } else { lf }
}

/// Comparing the first and last hits catches overlapping matches too,
/// without collecting every position in a repetitive note.
fn unique_match(text: &str, find: &str) -> Result<usize, String> {
    let Some(at) = text.find(find) else {
        return Err(match nearly(text, find) {
            Some(close) => format!("find must match exactly, spaces included. This is close:\n{close}"),
            None => "find wasn't found in the note (it must match exactly, including spaces)".into(),
        });
    };
    if text.rfind(find) != Some(at) {
        let mut lines: Vec<usize> = text.match_indices(find).take(9).map(|(b, _)| text[..b].matches('\n').count() + 1).collect();
        lines.dedup();
        let lines: Vec<String> = lines.iter().map(usize::to_string).collect();
        return Err(format!("find occurs more than once (lines {}). Include more text around it so it occurs once", lines.join(", ")));
    }
    Ok(at)
}

/// The lines of `text` that `find` would match but for spaces, capitals and
/// curly quotes, so the assistant can copy them.
fn nearly(text: &str, find: &str) -> Option<String> {
    let plain = |s: &str| {
        let s: String = s.chars().map(|c| match c { '\u{2018}' | '\u{2019}' => '\'', '\u{201c}' | '\u{201d}' => '"', '\u{2013}' | '\u{2014}' => '-', c => c }).collect();
        s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
    };
    let want: Vec<String> = find.lines().map(plain).filter(|l| !l.is_empty()).collect();
    if want.is_empty() || find.len() > 2_000 {
        return None;
    }
    let lines: Vec<(&str, String)> = text.lines().map(|l| (l, plain(l))).filter(|(_, p)| !p.is_empty()).collect();
    let at = lines.windows(want.len()).position(|w| w.iter().zip(&want).all(|((_, have), want)| have.contains(want.as_str())))?;
    let close = lines[at..at + want.len()].iter().map(|(l, _)| *l).collect::<Vec<_>>().join("\n");
    (close.len() <= 4_000).then_some(close)
}

/// Reads expose LF. Map the unique match back to the original byte range,
/// even when the file has a mixture of LF and CRLF.
fn edit_text(old: &str, find: &str, replace: &str) -> Result<String, String> {
    let mut new = old.to_owned();
    new.replace_range(match_in(old, find)?, &inserted(old, replace));
    Ok(new)
}

/// Where `find` is in `old`, whichever line endings either of them has.
fn match_in(old: &str, find: &str) -> Result<Range<usize>, String> {
    let lf = |s: &str| s.contains("\r\n").then(|| s.replace("\r\n", "\n"));
    let view = lf(old);
    let needle = lf(find);
    let find = needle.as_deref().unwrap_or(find);
    let at = unique_match(view.as_deref().unwrap_or(old), find)?;
    let original = |mut offset: usize| {
        if view.is_none() {
            return offset;
        }
        for (cr, _) in old.match_indices("\r\n") {
            if cr >= offset {
                break;
            }
            offset += 1;
        }
        offset
    };
    Ok(original(at)..original(at + find.len()))
}

/// Read complete lines when possible. Split a very long first line at a
/// character boundary, with a 1-based continuation on that same line.
/// Also returns the bytes of the text it holds.
pub(super) fn read_page(rel: &str, text: &str, a: &Args) -> Result<(String, Range<usize>), String> {
    let first = a.count("offset", 1, usize::MAX >> 1)?.max(1);
    let column = a.count("column", 1, usize::MAX >> 1)?.max(1);
    let limit = a.limit(READ_LINES, 5_000)?;
    let total = text.lines().count();
    // Only a read that gets to the end gives the version `write` asks for:
    // after a first page the rest would be lost unseen.
    let version = version_of(text);
    if first > total {
        return Ok((format!("{rel} ({total} lines, end of note)\n"), 0..0));
    }
    let mut out = String::new();
    let mut last = first - 1;
    let mut remaining = READ_CHARS;
    let mut shown = 0..0;
    let at = |part: &str| part.as_ptr() as usize - text.as_ptr() as usize;
    for (i, line) in text.lines().skip(first - 1).take(limit).enumerate() {
        let skip = if i == 0 { column - 1 } else { 0 };
        let mut chars = line.chars().skip(skip);
        if skip > 0 && chars.clone().next().is_none() {
            return Err(format!("column {column} is past the end of line {first}"));
        }
        if i == 0 {
            let rest = if skip > 0 { line.char_indices().nth(skip).map_or(line.len(), |(b, _)| b) } else { 0 };
            shown.start = at(line) + rest;
        }
        let len = chars.clone().take(remaining + 1).count();
        if len > remaining {
            if i != 0 {
                break;
            }
            out.extend(chars.take(remaining));
            shown.end = shown.start + out.len();
            return Ok((format!("{rel} line {first} of {total}, column {column}\n{out}\n(more: offset={first}, column={})\n", column + remaining), shown));
        }
        out.extend(&mut chars);
        out.push('\n');
        shown.end = at(line) + line.len();
        remaining = remaining.saturating_sub(len + 1);
        last += 1;
        if remaining == 0 {
            break;
        }
    }
    let header = if first == 1 && column == 1 && last == total {
        format!("{rel} ({total} lines, version {version})\n")
    } else {
        let end = if last == total { format!(", version {version}") } else { String::new() };
        let suffix = if column == 1 { String::new() } else { format!(", starting at column {column}") };
        format!("{rel} lines {first}-{last} of {total}{suffix}{end}\n")
    };
    let mut out = header + &out;
    if last < total {
        out.push_str(&format!("(more: offset={})\n", last + 1));
    }
    Ok((out, shown))
}

fn read(cx: &mut Cx, a: &Args) -> Outcome {
    let path = a.need_str("path")?;
    let allowed = cx.settings.mcp.notes_pictures;
    let found = resolve_note(cx.notes, path);
    let target = match found {
        // Not a note: a picture in the notes folder, shown larger than in one.
        Err(_) if web::is_address(path) || images::attach::looks_like_image(Path::new(path.trim())) => {
            if !allowed {
                return Err("Not allowed: the user has turned off seeing pictures for assistants in Magnetite (Settings > AI assistants).".into());
            }
            let mut pictures = Pictures::allowed(&cx.settings.mcp, FULL_SIDE);
            let full = pictures::typed(path);
            let inside = path.trim().trim_start_matches('/').replace('\\', "/");
            // In a folder the user picked, or anywhere they allow, its full
            // path; else one in the notes folder.
            let elsewhere = full.is_absolute()
                && (pictures.folders.iter().any(|f| full.starts_with(f)) || pictures.from != PictureSource::Folders && !cx.notes.root.join(&inside).is_file());
            let rel = if web::is_address(path) {
                path.trim().to_owned()
            } else if elsewhere {
                full.to_str().ok_or("path can't be used")?.to_owned()
            } else {
                inside
            };
            pictures.items.push(Picture { rel: rel.clone(), line: None });
            cx.pictures = pictures;
            return Ok(rel);
        }
        _ => Target::find(cx.notes, path)?,
    };
    let rel = target.rel.clone();
    let mut text = read_note(cx.notes, &rel)?;
    if !target.under.is_empty() {
        // Lines count from the part's heading.
        text = text[target.range(&text, cx.settings)?].trim_end().to_owned();
    }
    let (mut out, shown) = read_page(&target.label(), &text, a)?;
    if target.under.is_empty() && shown.start == 0 && shown.end > 0 && shown.end < text.trim_end().len() {
        out.push_str(&sections::rest(&rel, &text, shown.end, cx.settings));
    }
    let wanted = a.bool("pictures")?.unwrap_or(true);
    let markdown = Format::of(&rel).is_some_and(|f| f.editing(cx.settings.markdown_in_text) == Format::Markdown);
    if !markdown || !wanted {
        return Ok(out);
    }
    let (pictures, outside) = Pictures::in_note(&rel, &text, shown, &cx.notes.root, &cx.settings.mcp);
    if !allowed {
        if !pictures.items.is_empty() {
            out.push_str("(The user has turned off pictures for assistants)\n");
        }
        return Ok(out);
    }
    if !outside.is_empty() {
        let lines: Vec<String> = outside.iter().map(usize::to_string).collect();
        out.push_str(&format!("(Not shown, kept outside the notes folder: pictures on line {})\n", lines.join(", ")));
    }
    cx.pictures = pictures;
    Ok(out)
}

fn notes(cx: &mut Cx, a: &Args) -> Outcome {
    let action = a.action(access::NOTE_ACTIONS)?;
    // Pick up files added or removed since the last look.
    cx.notes.scan();
    match action {
        "history" => super::history::note_versions(cx, a),
        "restore" => super::history::note_to_version(cx, a),
        "list" => {
            let folder = folder_arg(cx.notes, a)?;
            let query = a.str("query")?.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
            let (limit, offset) = (a.limit(50, MAX_ROWS)?, a.count("offset", 0, usize::MAX >> 1)?);
            let mut found: Vec<_> = cx
                .notes
                .notes()
                .filter(|e| folder.as_deref().is_none_or(|f| in_folder(&e.rel, f)))
                .filter(|e| query.as_deref().is_none_or(|q| model::contains_ci(&e.rel, q) || model::contains_ci(&e.name, q)))
                .collect();
            found.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.rel.cmp(&b.rel)));
            let rows = found.iter().skip(offset).take(limit).map(|e| {
                let when = e.modified.map(|m| chrono::DateTime::<chrono::Local>::from(m).format("%Y-%m-%d").to_string());
                format!("{} \u{b7} {} \u{b7} {}", e.rel, when.unwrap_or_default(), size(e.len))
            });
            Ok(page(found.len(), offset, "notes", rows))
        }
        "search" => {
            let query = a.need_str("query")?;
            let terms = search_terms(query);
            if terms.is_empty() {
                return Err("query is required".into());
            }
            let (limit, offset) = (a.limit(DEFAULT_ROWS, MAX_ROWS)?, a.count("offset", 0, usize::MAX >> 1)?);
            let folder = match folder_arg(cx.notes, a) {
                Ok(folder) => folder,
                Err(e) => {
                    let Some(rel) = find_note(cx.notes, a.need_str("path")?.trim())? else { return Err(e) };
                    return search_note(cx.notes, &rel, &terms, limit, offset);
                }
            };
            let hits = cx.notes.search_all(&terms, |rel| folder.as_deref().is_none_or(|f| in_folder(rel, f)));
            if hits.is_empty() {
                return Ok(format!("No note mentions {}\n", query.trim()));
            }
            let mut out = String::new();
            for hit in hits.iter().skip(offset).take(limit) {
                match &hit.line {
                    None => out.push_str(&format!("{} (name)\n", hit.rel)),
                    Some((line, text)) => out.push_str(&format!("{}:{line}: {text}\n", hit.rel)),
                }
            }
            let next = offset.saturating_add(limit);
            if next < hits.len() {
                out.push_str(&format!("({} notes in all; more: offset={next})\n", hits.len()));
            } else if out.is_empty() {
                out.push_str(&format!("(End of results: {} notes)\n", hits.len()));
            }
            Ok(out)
        }
        "read" => read(cx, a),
        "outline" => {
            let target = Target::find(cx.notes, a.need_str("path")?)?;
            sections::outline(&target, &read_note(cx.notes, &target.rel)?, cx.settings)
        }
        "find_pictures" => {
            let find = Find { query: a.str("query")?.unwrap_or("").trim().to_lowercase(), offset: a.count("offset", 0, usize::MAX >> 1)?, limit: a.limit(DEFAULT_ROWS, MAX_ROWS)? };
            let s = &cx.settings.mcp;
            let folders = match a.str("path")?.map(str::trim).filter(|p| !p.is_empty()) {
                None => pictures::usual_folders(s),
                Some(path) => vec![pictures::folder(s, path, &cx.notes.root)?],
            };
            cx.pictures = Pictures { folders, find: Some(find), ..Pictures::default() };
            Ok(String::new())
        }
        "add_picture" => add_picture(cx, a),
        "draw" => add_drawing(cx, a),
        "create" => {
            let text = a.str("text")?.unwrap_or("");
            let rel = create_note(cx, a.need_str("path")?, text)?;
            cx.touched.push(rel.clone());
            Ok(format!("Created {rel}"))
        }
        "write" => {
            let text = a.need_str("text")?;
            let seen = a.str("version")?.ok_or("write replaces the whole note: read it to its end first and give the version that shows (or use append or edit)")?;
            let target = Target::find(cx.notes, a.need_str("path")?)?;
            let cx_settings = cx.settings;
            let mut now = String::new();
            change_part(cx, &target, |old| {
                // As `read` shows it: a part goes without the blank lines at its end.
                if version_of(if target.under.is_empty() { old } else { old.trim_end() }) != seen.trim() {
                    return Err("The note isn't as it was at that version. Read it again, so newer text isn't lost. Nothing was changed.".into());
                }
                let mut new = inserted(old, text);
                if !target.under.is_empty() {
                    if text.trim().is_empty() {
                        // The part goes, its heading too.
                        return Ok(String::new());
                    }
                    // Text that begins with a heading of its own rank, or a higher one, replaces it.
                    let rank = |text: &str| sections::headings(&target.rel, text, cx_settings).first().filter(|h| text[..h.range.start].trim().is_empty()).map(|h| h.rank);
                    let keeps = rank(&new).is_none_or(|new| rank(old).is_some_and(|old| old < new));
                    if keeps {
                        let heading = old.lines().next().unwrap_or_default();
                        new = format!("{heading}{}{new}", newline(old));
                    }
                }
                now = version_of(if target.under.is_empty() { &new } else { new.trim_end() });
                Ok(new)
            })?;
            // On its own line: the window shows the user the first.
            Ok(format!("Wrote {}\nversion {now}", target.label()))
        }
        "link" => link_note(cx, a),
        // These move files and keep links working, on the app's whole state.
        "links" | "move" | "delete" => Err(format!("notes {action} runs through Magnetite's notes, not on plain files")),
        "append" => {
            let text = a.need_str("text")?;
            let target = Target::find(cx.notes, a.need_str("path")?)?;
            change_part(cx, &target, |old| {
                let nl = newline(if old.contains('\n') { old } else { text });
                // Under a heading, before the blank lines that end the part.
                let mut new = if target.under.is_empty() { old } else { old.trim_end() }.to_owned();
                if !new.is_empty() && !new.ends_with('\n') {
                    new.push_str(nl);
                }
                new.push_str(&inserted(old, text));
                if !text.ends_with('\n') {
                    new.push_str(nl);
                }
                Ok(new)
            })
            .map(|()| format!("Appended to {}", target.label()))
        }
        _ => {
            let find = a.need_str("find")?;
            let replace = a.need_str("replace")?;
            if find.is_empty() {
                return Err("find can't be empty".into());
            }
            let target = Target::find(cx.notes, a.need_str("path")?)?;
            change_part(cx, &target, |old| edit_text(old, find, replace))?;
            Ok(format!("Edited {}", target.label()))
        }
    }
}

/// Put a wiki link to the note `to` into the note at `path`: around the one
/// occurrence of `find`, or on a line of its own at the end. The link is the
/// shortest that leads there from that note, as the editor writes it.
fn link_note(cx: &mut Cx, a: &Args) -> Outcome {
    let from = Target::find(cx.notes, a.need_str("path")?)?;
    let rel = from.rel.clone();
    if Format::of(&rel) != Some(Format::Markdown) {
        return Err(format!("Links work in Markdown notes, and {rel} isn't one"));
    }
    let to = Target::find(cx.notes, a.need_str("to")?)?;
    let target = to.label();
    if to.rel == rel && to.under.is_empty() {
        return Err("A note can't link to itself".into());
    }
    let names = crate::notes::links::Names::new(&cx.notes.entries, &cx.store.note_aliases);
    let mut dest = if to.rel == rel { String::new() } else { names.wiki_dest(&to.rel, &rel) };
    if !to.under.is_empty() {
        // As the note writes it, and only one that following the link finds.
        let text = read_note(cx.notes, &to.rel)?;
        let start = to.range(&text, cx.settings)?.start;
        let all = sections::headings(&to.rel, &text, cx.settings);
        let title = all.iter().find(|h| h.range.start == start).map_or("", |h| h.title.as_str());
        let first = all.iter().find(|h| crate::notes::links::heading_matches(&h.title, title));
        if title.contains('[') || first.is_none_or(|h| h.range.start != start) {
            return Err(format!("A link can't lead to this heading: another \u{201c}{title}\u{201d} comes before it, or it holds a bracket. Link to the note, or edit the heading"));
        }
        dest = format!("{dest}#{}", crate::notes::links::encode_wiki(title));
    }
    let find = a.str("find")?.filter(|f| !f.is_empty());
    let link = match find {
        Some(f) if f.contains(['\n', '\r']) || f.contains("[[") || f.contains("]]") => {
            return Err("find must be text on one line, outside any link".into());
        }
        // The text stays as it was; the link leads to the note.
        Some(f) if f != dest => format!("[[{dest}|{f}]]"),
        // As the editor writes it: a file named otherwise shows its title.
        Some(_) => format!("[[{dest}]]"),
        None => match names.shown_as(&to.rel).filter(|_| to.rel != rel) {
            Some(title) => format!("[[{dest}|{}]]", crate::notes::links::label_for(&title, &dest)),
            None => format!("[[{dest}]]"),
        },
    };
    let written = link.clone();
    change_part(cx, &from, |old| {
        use crate::notes::markdown;
        // The new text, where the link starts in it, and how much text it replaced.
        let (new, at, replaced) = match find {
            None => {
                let mut new = if from.under.is_empty() { old } else { old.trim_end() }.to_owned();
                if !new.is_empty() && !new.ends_with('\n') {
                    new.push_str(newline(old));
                }
                let at = new.len();
                new.push_str(&written);
                new.push_str(newline(old));
                (new, at, 0)
            }
            Some(find) => {
                let at = unique_match(old, find)?;
                // The text that shows as a link, found in one pass.
                if markdown::link_text_ranges(old).iter().any(|r| r.start < at + find.len() && at < r.end) {
                    return Err("find is already part of a link".into());
                }
                (format!("{}{written}{}", &old[..at], &old[at + find.len()..]), at, find.len())
            }
        };
        // The note's links must be the ones it had, where they were, and the
        // new one: find over a link's destination or brackets, or anything
        // in code, would break a link or leave the new one dead text.
        let links = |text: &str| {
            let mut all = Vec::new();
            markdown::for_each_link(text, |l| all.push((l.dest.to_owned(), l.range.start)));
            all
        };
        let end = at + replaced;
        let mut want: Vec<_> = links(old).into_iter().map(|(d, i)| (d, if i >= end && replaced > 0 { i - replaced + written.len() } else { i })).collect();
        want.push((dest.clone(), at + 2));
        want.sort_by_key(|(_, i)| *i);
        if links(&new) != want {
            return Err(match find {
                Some(_) => "find is part of a link or code there; pick text outside them".into(),
                None => "The note ends inside a code block, where a link wouldn't work; give find to link some text".into(),
            });
        }
        Ok(new)
    })?;
    Ok(format!("Linked {} to {target} with {link}", from.label()))
}

/// Copy a picture into the notes folder from where the user lets pictures
/// come from, and show it in a note.
fn add_picture(cx: &mut Cx, a: &Args) -> Outcome {
    let target = Target::find(cx.notes, a.need_str("path")?)?;
    let rel = target.rel.clone();
    if !cx.notes.holds_image_links(&rel) {
        return Err(format!("{rel} can't show pictures: only Markdown notes can"));
    }
    let file = a.need_str("file")?.trim();
    let s = &cx.settings.mcp;
    let cannot = |why: String| if web::is_data(file) { format!("The picture can't be added: {why}") } else { format!("{file} can't be added: {why}") };
    let source = match a.str(MADE)? {
        Some(made) => Path::new(made).to_owned(),
        None => {
            let path = pictures::typed(file);
            if !path.is_absolute() {
                return Err("file must be a full path, as find_pictures lists it, or an https address".into());
            }
            let root = (s.pictures_from != PictureSource::Folders).then_some(cx.notes.root.as_path());
            let folders = s.picture_folders.iter().map(Path::new).chain(root);
            picture_in(&path, folders, root, "a folder the user picked for pictures (notes find_pictures lists what is)").map_err(cannot)?
        }
    };
    if std::fs::metadata(&source).is_ok_and(|m| m.len() > MAX_ADDED) {
        return Err(cannot(format!("it is larger than {} MB", MAX_ADDED / (1024 * 1024))));
    }
    // Look before copying, so that a wrong `find` leaves no copy behind.
    let find = a.str("find")?.filter(|f| !f.is_empty());
    let text = read_note(cx.notes, &rel)?;
    with_picture(&text[target.range(&text, cx.settings)?], find, "![](a.png)")?;
    let storage = match images::attach::storage_for(&rel, cx.settings.image_storage) {
        // The note is to keep the picture, whatever becomes of the folder.
        ImageStorage::LinkOriginal => images::attach::storage_for(&rel, ImageStorage::NoteFolder),
        storage => storage,
    };
    let added = cx.notes.add_image(&rel, &source, storage, &cx.notes.image_folder).map_err(|e| cannot(e.to_string()))?;
    let alt = a.str("text")?.map(alt_text).filter(|t| !t.is_empty()).unwrap_or_else(|| added.alt.clone());
    let markup = images::links::markup(&alt, &added.dest);
    show_added(cx, &target, find, &markup, added).map(|(rel, _)| {
        let from = if web::is_address(file) { format!(" from {}", web::site(file)) } else { String::new() };
        format!("Added a picture{from} to {rel}\n{markup}")
    })
}

/// Keep a drawing the server made from the assistant's text, and show it: a
/// new one, or in place of the one in `file`.
fn add_drawing(cx: &mut Cx, a: &Args) -> Outcome {
    let Some(png) = a.str(MADE)? else { return Ok(super::draw::HELP.into()) };
    let target = Target::find(cx.notes, a.need_str("path")?)?;
    let rel = target.rel.clone();
    if !cx.notes.holds_image_links(&rel) {
        return Err(format!("{rel} can't show drawings: only Markdown notes can"));
    }
    let byte = |pair: &[u8]| std::str::from_utf8(pair).ok().and_then(|p| u8::from_str_radix(p, 16).ok());
    let png = png.as_bytes().chunks(2).map(byte).collect::<Option<Vec<u8>>>().ok_or("The drawing arrived damaged")?;
    let opened = crate::notes::drawing::file::read(&png).map_err(|e| e.to_string())?.ok_or("The drawing arrived damaged")?;
    let title = a.str("text")?.map(alt_text).filter(|t| !t.is_empty());
    let storage = images::attach::storage_for(&rel, cx.settings.image_storage);
    let keep = |cx: &Cx, name: &str| {
        let added = cx.notes.add_made_image(&rel, &png, name, opened.shown.round() as u16, storage, &cx.notes.image_folder);
        added.map_err(|e| format!("The drawing can't be kept: {e}"))
    };
    let text = read_note(cx.notes, &rel)?;
    let (file, line, said) = if let Some(old) = a.str("file")? {
        if a.str("find")?.is_some_and(|f| !f.is_empty()) {
            return Err("find is for a new drawing: this one stays where it is".into());
        }
        // Again what the assistant saw: the window can have saved it since.
        let was = redraw::open(&cx.notes.root, old)?;
        if a.str("version")? != Some(redraw::version(&was.drawing).as_str()) {
            return Err(redraw::STALE.into());
        }
        let relink = |part: &str, dest: &str| redraw::relink(part, &rel, old, dest, title.as_deref(), opened.shown / was.shown);
        // Look before keeping it, so that a note without it leaves nothing behind.
        relink(&text[target.range(&text, cx.settings)?], "a.png")?;
        let added = keep(cx, &redraw::next_name(&cx.notes.root, old))?;
        let (dest, file) = (added.dest.clone(), added.file.clone());
        let (rel, line) = keep_added(cx, &target, added, &dest, |part| relink(part, &dest))?;
        let said = format!(
            "Changed a drawing in {rel}\nThe one before stays as {old}, and an earlier version of the note shows it.\n{}",
            redraw::items(file.as_deref().unwrap_or(old), &opened, cx.settings)
        );
        (file, line, said)
    } else {
        let find = a.str("find")?.filter(|f| !f.is_empty());
        with_picture(&text[target.range(&text, cx.settings)?], find, "![](a.png)")?;
        let name: String = title.unwrap_or_else(|| "Diagram".into()).chars().take(60).collect();
        // With its ending, since a title may hold a dot.
        let added = keep(cx, &format!("{}.png", name.trim()))?;
        let (markup, file) = (added.markup.clone(), added.file.clone());
        let (rel, line) = show_added(cx, &target, find, &markup, added)?;
        let said = format!("Drew a diagram in {rel}\n{markup}\nThe user can edit it in Magnetite, and draw with its path as file changes it.");
        (file, line, said)
    };
    if let Some(file) = file.filter(|_| cx.settings.mcp.notes_pictures) {
        // So that the assistant sees how it came out.
        cx.pictures = Pictures::allowed(&cx.settings.mcp, cx.settings.mcp.picture_size.side());
        cx.pictures.items.push(Picture { rel: file, line: Some(line) });
    }
    Ok(said)
}

/// Put `markup` for a picture that was just `added` into the note, or take
/// the picture's file back. Returns the note and the line it is on.
fn show_added(cx: &mut Cx, target: &Target, find: Option<&str>, markup: &str, added: images::attach::Added) -> Result<(String, usize), String> {
    keep_added(cx, target, added, markup, |part| with_picture(part, find, markup))
}

/// Change a part of the note so that it shows `added`, or take the file
/// back. The line is the one `mark` is on.
fn keep_added(cx: &mut Cx, target: &Target, added: images::attach::Added, mark: &str, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<(String, usize), String> {
    let copy = added.file.filter(|_| !added.reused).and_then(|f| cx.notes.identity_of(&f).map(|identity| (f, identity)));
    let mut line = 0;
    let settings = cx.settings;
    let changed = change_note(cx, &target.rel, |old| {
        let new = target.edit(old, settings, edit)?;
        line = new.find(mark).map_or(0, |at| new[..at].matches('\n').count()) + 1;
        Ok(new)
    });
    if let (Err(_), Some((file, identity))) = (&changed, copy) {
        let _ = cx.notes.discard_copy(&file, identity);
    }
    changed.map(|rel| (rel, line))
}

/// `text` with the picture `markup` in a paragraph of its own: after the
/// line `find` ends on, or the table or equation that line is in, or at the
/// end. The rest of the note stays as it is.
fn with_picture(text: &str, find: Option<&str>, markup: &str) -> Result<String, String> {
    let at = match find {
        Some(find) => {
            let found = match_in(text, find)?;
            let end = found.start + text[found].trim_end_matches(['\r', '\n']).len();
            after_block(text, end)
        }
        None => text.trim_end().len(),
    };
    let nl = newline(text);
    let (before, after) = text.split_at(at);
    let mut new = before.to_owned();
    if !before.trim().is_empty() {
        new.push_str(nl);
        new.push_str(nl);
    }
    let start = new.len();
    new.push_str(markup);
    let rest = after.trim_start_matches(['\r', '\n']);
    if rest.is_empty() {
        new.push_str(nl);
    } else {
        // One blank line after it, with the breaks the note has where it has them.
        for _ in after[..after.len() - rest.len()].matches('\n').count()..2 {
            new.push_str(nl);
        }
        new.push_str(after);
    }
    if !crate::notes::markdown::images(&new).iter().any(|i| i.markup == (start..start + markup.len())) {
        return Err("A picture doesn't show at that place, such as inside code. Give another find, or none for the end of the note".into());
    }
    Ok(new)
}

/// The end of the line that `at` is in, or of the front matter, table or
/// equation around it, which a paragraph would break.
fn after_block(text: &str, at: usize) -> usize {
    use crate::notes::markdown::rich::{Doc, Kind};
    let mut end = 0;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let line_end = end + line.trim_end().len();
        end += line.len();
        if i == 0 && line.trim_end() != "---" {
            break;
        }
        if i > 0 && line.trim_end() == "---" {
            if at <= line_end {
                return line_end;
            }
            break;
        }
    }
    let doc = Doc::parse(text);
    let around = doc.blocks.iter().find(|b| (b.range.start..=b.range.end).contains(&at) && matches!(b.kind, Kind::Table(_) | Kind::Equation(_)));
    around.map_or_else(|| at + text[at..].lines().next().map_or(0, str::len), |b| b.range.end)
}

/// Text for a picture's description: one line, with nothing in it that
/// would end it.
fn alt_text(text: &str) -> String {
    let text: String = text.chars().filter(|c| !matches!(c, '[' | ']' | '\\' | '|' | '`' | '<' | '>')).collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect()
}

/// Identifies a note's text as `read` shows it, so that `write` replaces only
/// what the assistant has seen. Eight digits are enough to notice a change.
pub(super) fn version_of(text: &str) -> String {
    let lf = text.contains("\r\n").then(|| text.replace("\r\n", "\n"));
    let hash = crate::notes::store::hash_str(lf.as_deref().unwrap_or(text));
    format!("{:08x}", (hash ^ (hash >> 32)) as u32)
}

/// The folder a list or search stays in, in any case. One that isn't there
/// is an error: "no notes" would say something else.
fn folder_arg(notes: &NoteStore, a: &Args) -> Result<Option<String>, String> {
    let Some(want) = a.str("path")?.map(|p| p.trim().trim_matches('/')).filter(|p| !p.is_empty()) else { return Ok(None) };
    let lower = want.to_lowercase();
    let mut dirs = notes.entries.iter().filter(|e| e.is_dir).map(|e| e.rel.as_str());
    let found = dirs.clone().find(|d| *d == want).or_else(|| dirs.find(|d| d.to_lowercase() == lower));
    found.map(|d| Some(d.to_owned())).ok_or_else(|| format!("No folder {want}/"))
}

/// The lines of one note that have any of `terms`.
fn search_note(notes: &NoteStore, rel: &str, terms: &[String], limit: usize, offset: usize) -> Outcome {
    let text = read_note(notes, rel)?;
    let hits: Vec<(usize, &str)> = text.lines().enumerate().filter(|(_, l)| terms.iter().any(|t| model::contains_ci(l, t))).collect();
    let rows = hits.iter().skip(offset).take(limit).map(|(i, l)| format!("{rel}:{}: {}", i + 1, crate::widgets::ellipsize(l.trim(), 300)));
    Ok(page(hits.len(), offset, "lines", rows))
}

fn in_folder(rel: &str, folder: &str) -> bool {
    rel.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// The words of a search, lowercase. Text in double quotes is one of them.
fn search_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for (i, part) in query.to_lowercase().split('"').enumerate() {
        if i % 2 == 1 {
            terms.push(part.trim().to_owned());
        } else {
            terms.extend(part.split_whitespace().map(str::to_owned));
        }
    }
    terms.retain(|t| !t.is_empty());
    let mut seen = std::collections::HashSet::new();
    terms.retain(|t| seen.insert(t.clone()));
    terms
}

pub(super) fn size(len: u64) -> String {
    if len < 1024 { format!("{len} B") } else { format!("{:.1} KB", len as f64 / 1024.0) }
}

/// A note's path from what an assistant wrote: the exact path, the path
/// without its extension, or a note name that only one note has.
pub fn resolve_note(notes: &NoteStore, path: &str) -> Result<String, String> {
    let want = path.trim().trim_start_matches('/');
    if want.is_empty() {
        return Err("path is required".into());
    }
    find_note(notes, want)?.ok_or_else(|| {
        // Those with all of its words in their name, or its name in them.
        let name = format::label(want).to_lowercase();
        let near = |rel: &str| {
            let label = notes.label(rel).to_lowercase();
            (label.chars().count() > 3 && name.contains(&label)) || name.split_whitespace().all(|w| label.contains(w))
        };
        let near: Vec<&str> = notes.notes().map(|e| e.rel.as_str()).filter(|r| !name.trim().is_empty() && near(r)).take(5).collect();
        let hint = if near.is_empty() { "try notes search".to_owned() } else { format!("did you mean {}?", near.join(", ")) };
        format!("No note \u{201c}{want}\u{201d}; {hint}")
    })
}

/// A missing note may still be a folder. Ambiguous names stay errors.
pub(super) fn find_note(notes: &NoteStore, want: &str) -> Result<Option<String>, String> {
    let all: Vec<&str> = notes.notes().map(|e| e.rel.as_str()).collect();
    if let Some(rel) = all.iter().find(|r| **r == want) {
        return Ok(Some((*rel).to_owned()));
    }
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    let mut matches: Vec<&str> = all.iter().copied().filter(|r| same(r, want)).collect();
    if matches.is_empty() {
        matches = all.iter().copied().filter(|r| same(strip_ext(r), want)).collect();
    }
    if matches.is_empty() && !want.contains('/') {
        matches = all.iter().copied().filter(|r| same(format::label(r), want) || same(format::stem(r), want)).collect();
        if matches.is_empty() {
            matches = all.iter().copied().filter(|r| same(&notes.label(r), want) || same(notes.title(r), want)).collect();
        }
    }
    match matches.as_slice() {
        [one] => Ok(Some((*one).to_owned())),
        [] => Ok(None),
        many => Err(format!("\u{201c}{want}\u{201d} could be: {}", many.iter().take(8).copied().collect::<Vec<_>>().join(", "))),
    }
}

/// The path without its extension: `School/Essay` for `School/Essay.md`.
fn strip_ext(rel: &str) -> &str {
    match format::ext_of(rel) {
        Some(ext) => &rel[..rel.len() - ext.len() - 1],
        None => rel,
    }
}

fn read_note(notes: &NoteStore, rel: &str) -> Result<String, String> {
    match notes.open(rel) {
        Ok(note) => Ok(note.text),
        Err(e) => Err(e.to_string()),
    }
}

/// A NUL byte near the start marks a file as binary, as the note store
/// reads it: the editor would refuse the note.
const NOT_TEXT: &str = "text can't contain NUL characters";

fn looks_binary(text: &str) -> bool {
    text.as_bytes()[..text.len().min(8192)].contains(&0)
}

/// Change a note through the store, which keeps the replaced text as a
/// version and refuses files that aren't plain UTF-8 text.
fn change_note(cx: &mut Cx, path: &str, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<String, String> {
    let rel = resolve_note(cx.notes, path)?;
    // Same limits as the editor: a huge or binary file is left alone.
    cx.notes.open(&rel).map_err(|e| e.to_string())?;
    let mut failure = None;
    let changed = cx
        .notes
        .rewrite(&rel, |old| match edit(old) {
            Ok(new) if new.len() as u64 > MAX_EDIT_BYTES => {
                failure = Some("The note would be too large to edit".to_string());
                None
            }
            Ok(new) if looks_binary(&new) => {
                failure = Some(NOT_TEXT.to_string());
                None
            }
            Ok(new) => Some(new),
            Err(e) => {
                failure = Some(e);
                None
            }
        })
        .map_err(|e| format!("Couldn't change {rel}: {e}"))?;
    if let Some(e) = failure {
        return Err(e);
    }
    if changed {
        cx.touched.push(rel.clone());
    }
    Ok(rel)
}

/// Change a note, or the part of it that `target` names.
fn change_part(cx: &mut Cx, target: &Target, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
    let settings = cx.settings;
    change_note(cx, &target.rel, |old| target.edit(old, settings, edit)).map(|_| ())
}

fn create_note(cx: &mut Cx, path: &str, text: &str) -> Result<String, String> {
    let path = path.trim().trim_matches('/');
    // It would take the place of that part in later calls. "C# basics" is a name.
    if let Ok(part) = Target::find(cx.notes, path) {
        if !part.under.is_empty() && path.contains(&format!("#{}", part.under)) {
            return Err(format!("{} is a note: append to it to add the heading \u{201c}{}\u{201d}", part.rel, part.under));
        }
    }
    if text.len() as u64 > MAX_EDIT_BYTES {
        return Err("The note would be too large to edit".into());
    }
    if looks_binary(text) {
        return Err(NOT_TEXT.into());
    }
    let (parent, file) = match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    };
    // Every folder named as typed names it (no hidden or image folders).
    let mut folders = Vec::new();
    for part in parent.split('/').filter(|p| !p.trim().is_empty()) {
        let clean = sanitize_component(part).ok_or_else(|| format!("\u{201c}{part}\u{201d} can't be a folder name"))?;
        if clean.ends_with(crate::notes::images::ASSETS_SUFFIX) {
            return Err(format!("\u{201c}{clean}\u{201d} is the name of a note's image folder"));
        }
        folders.push(clean);
    }
    if folders.len() >= MAX_DEPTH {
        return Err("Folders are nested too deeply".into());
    }
    let (title, ext) = match format::split_ext(file) {
        Some((stem, ext)) if Format::from_ext(ext).is_some() => (stem, ext.to_owned()),
        _ => (file, cx.settings.note_kind().note_format().ext().to_owned()),
    };
    if sanitize_component(title).is_none() {
        return Err("path needs a note name, like Folder/Name".into());
    }
    // Each folder by the name it has, or gets, on disk.
    let mut parent = String::new();
    for folder in folders {
        let path = cx.notes.folder_now(&if parent.is_empty() { folder.clone() } else { format!("{parent}/{folder}") });
        parent = if cx.notes.naming.formats(true) && !cx.notes.exists(&path) {
            cx.notes.create_dir(&parent, &folder).map_err(|e| format!("Couldn't make the folder {folder}: {e}"))?
        } else {
            path
        };
    }
    cx.notes.create_file(&parent, title, &ext, text).map_err(|e| format!("Couldn't create the note: {e}"))
}

// ---------------------------------------------------------------------------
// Calendar
// ---------------------------------------------------------------------------

fn calendar(cx: &mut Cx, a: &Args) -> Outcome {
    match a.action(access::EVENT_ACTIONS)? {
        "organize" => super::organize::calendar(cx, a),
        "list" => {
            let from = match a.str("from")? {
                Some(f) => when(f, cx)?.0,
                None => cx.now.date(),
            };
            let days = a.count("days", 7, 42)?.max(1);
            let query = a.str("query")?.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
            let calendar = a.str("calendar")?.map(|name| match_calendar(cx.events, name).map(|c| c.id)).transpose()?;
            let wanted = |e: &Event| calendar.is_none_or(|c| e.calendar == c) && query.as_deref().is_none_or(|q| e.matches(q));
            if let (Some(q), None) = (&query, a.int("days")?) {
                return Ok(find_events(cx, a.str("from")?.map(|_| from), q, wanted));
            }
            let found = occurrences(cx.events, from, days, wanted);
            let mut out = String::new();
            let mut last_day = None;
            for (e, start) in &found {
                let d = start.date().max(from);
                if last_day != Some(d) {
                    out.push_str(&format!("{}:\n", day(d)));
                    last_day = Some(d);
                }
                out.push_str(&format!("- {}\n", event_line(cx.events, e, *start, start.date() < from)));
            }
            if out.is_empty() {
                out = format!("No events {} to {}\n", day(from), day(from + Duration::days(days as i64 - 1)));
            }
            let names: Vec<String> = cx
                .events
                .calendars_sorted()
                .iter()
                .map(|c| if c.read_only() { format!("{} (read-only)", c.name) } else { c.name.clone() })
                .collect();
            out.push_str(&format!("Calendars: {}\n", names.join(", ")));
            Ok(out)
        }
        "free" => planning::free(cx, a),
        "add" => {
            let title = model::clean_name(a.need_str("title")?, "");
            if title.is_empty() {
                return Err("title is required".into());
            }
            let calendar = match a.str("calendar")? {
                Some(name) => find_calendar(cx.events, name)?,
                None => cx.events.writable_default(),
            };
            let (d, time) = when(a.need_str("start")?, cx)?;
            let (start, end, all_day) = span(cx, d, time, a.str("end")?)?;
            let mut e = Event::new(calendar, title, start, end);
            e.all_day = all_day;
            e.location = a.str("location")?.unwrap_or("").to_owned();
            e.notes = a.str("notes")?.unwrap_or("").to_owned();
            if let Some(repeat) = a.str("repeat")? {
                e.repeat = repeat_rule(repeat, cx)?;
            }
            if !all_day {
                e.alert_min = cx.settings.calendar_alert_min;
            }
            apply_event_details(cx, &mut e, a)?;
            let id = cx.events.insert(e);
            let e = cx.events.event(id).ok_or("The event vanished")?;
            Ok(format!("Added {}", event_line_on(cx.events, e, e.start, false, true)))
        }
        "update" => {
            let mut id = a.id()?;
            let e = cx.events.event(id).cloned().ok_or_else(|| no_event(id))?;
            if cx.events.is_read_only(e.calendar) {
                return Err("That event is in a subscribed calendar, which is read-only".into());
            }
            // One occurrence of a series: it becomes an event of its own.
            if let Some(occ) = occurrence(cx, &e, a.str("date")?)? {
                id = cx.events.detach(id, occ).ok_or("Couldn't separate that occurrence")?;
            }
            if let Some(start) = a.str("start")? {
                move_event(cx, id, start)?;
            }
            if let Some(end) = a.str("end")? {
                let cur = cx.events.event(id).cloned().ok_or_else(|| no_event(id))?;
                let new_end = end_moment(cx, &cur, end)?;
                if new_end <= cur.start {
                    return Err("end must be after the start".into());
                }
                cx.events.resize(id, Scope::All, new_end).ok_or("Couldn't change the end")?;
            }
            let cal = a.str("calendar")?.map(|name| find_calendar(cx.events, name)).transpose()?;
            let repeat = a.str("repeat")?.map(|r| repeat_rule(r, cx)).transpose()?;
            let (title, location, notes) = (a.str("title")?, a.str("location")?, a.str("notes")?);
            if title.is_some_and(|t| t.trim().is_empty()) {
                return Err("title can't be empty".into());
            }
            if cal.is_some() || repeat.is_some() || title.is_some() || location.is_some() || notes.is_some() {
                if let Some(ev) = cx.events.event_mut(id) {
                    if let Some(t) = title {
                        ev.title = t.to_owned();
                    }
                    if let Some(l) = location {
                        ev.location = l.to_owned();
                    }
                    if let Some(n) = notes {
                        ev.notes = n.to_owned();
                    }
                    if let Some(c) = cal {
                        ev.calendar = c;
                    }
                    if let Some(r) = repeat {
                        ev.repeat = r;
                    }
                    ev.normalize();
                }
            }
            if let Some(mut e) = cx.events.event(id).cloned() {
                let before = e.clone();
                apply_event_details(cx, &mut e, a)?;
                if e != before {
                    // As in the app: an alert whose time has passed isn't shown now.
                    if e.alert_min != before.alert_min {
                        e.alerted = Some(cx.now);
                    }
                    e.normalize();
                    if let Some(ev) = cx.events.event_mut(id) {
                        *ev = e;
                    }
                }
            }
            let e = cx.events.event(id).ok_or_else(|| no_event(id))?;
            Ok(format!("Updated {}", event_line_on(cx.events, e, e.start, false, true)))
        }
        _ => {
            let id = a.id()?;
            let e = cx.events.event(id).cloned().ok_or_else(|| no_event(id))?;
            if cx.events.is_read_only(e.calendar) {
                return Err("That event is in a subscribed calendar, which is read-only".into());
            }
            let date = a.str("date")?;
            let series = a.bool("series")?.unwrap_or(false);
            if series && (date.is_some() || e.repeat.is_none()) {
                return Err("series=true only deletes a whole repeating event. Omit date for the whole series.".into());
            }
            if e.repeat.is_some() && date.is_none() && !series {
                return Err("Give date for one occurrence or series=true for the whole series".into());
            }
            match occurrence(cx, &e, date)? {
                Some(occ) => {
                    if !cx.events.delete_occurrence(id, occ) {
                        return Err(format!("#{id} doesn't occur on {}", day(occ.date())));
                    }
                    Ok(format!("Deleted {} on {} (the rest of the series stays)", e.title, day(occ.date())))
                }
                None => {
                    cx.events.delete(id);
                    Ok(format!("Deleted #{id} {}{}", e.title, if e.repeat.is_some() { " (whole series)" } else { "" }))
                }
            }
        }
    }
}

/// The fields add and update share that need nothing else of the calendar.
fn apply_event_details(cx: &Cx, e: &mut Event, a: &Args) -> Result<(), String> {
    if let Some(until) = a.str("until")? {
        e.repeat_until = if clears(until) {
            None
        } else if e.repeat.is_none() {
            return Err("until is the last day of a repeating event; this one doesn't repeat".into());
        } else {
            let last = when(until, cx)?.0;
            if last < e.start.date() {
                return Err(format!("until is before the first one on {}", day(e.start.date())));
            }
            Some(last)
        };
    }
    if let Some(minutes) = a.int("alert")? {
        const MOST: i64 = 4 * 7 * 24 * 60;
        if !(-1..=MOST).contains(&minutes) {
            return Err(format!("alert is in minutes before the start, from 0 to {MOST}, or -1 for none"));
        }
        e.alert_min = u32::try_from(minutes).ok();
    }
    if let Some(url) = a.str("url")? {
        url.trim().clone_into(&mut e.url);
    }
    Ok(())
}

/// The occurrence of a series that `date` names. For a single event the
/// date must be its own, so a mistaken id never changes another day's event.
fn occurrence(cx: &Cx, e: &Event, date: Option<&str>) -> Result<Option<NaiveDateTime>, String> {
    let Some(date) = date else { return Ok(None) };
    if date.trim().is_empty() {
        return Err("date is empty: give the occurrence's date".into());
    }
    let occ = when(date, cx)?.0.and_time(e.start.time());
    if e.repeat.is_none() {
        return if occ.date() == e.start.date() {
            Ok(None)
        } else {
            Err(format!("#{} is on {}, not {}", e.id, day(e.start.date()), day(occ.date())))
        };
    }
    if !e.occurs_at(occ) {
        return Err(format!("#{} doesn't occur on {}", e.id, day(occ.date())));
    }
    Ok(Some(occ))
}

fn no_event(id: Id) -> String {
    format!("No event #{id}")
}

/// Move an event to `start`. A series moves as a whole: when `start` falls
/// on one of its days it is measured from that occurrence ("10:00 on a
/// Tuesday it meets" changes only the time), otherwise it becomes the
/// series' first day. A date alone makes the event all day; a time makes an
/// all-day event timed.
fn move_event(cx: &mut Cx, id: Id, start: &str) -> Result<(), String> {
    let e = cx.events.event(id).cloned().ok_or_else(|| no_event(id))?;
    let (d, time) = when(start, cx)?;
    let occ = d.and_time(e.start.time());
    let from = if e.repeat.is_some() && e.occurs_at(occ) { occ } else { e.start };
    let target = match (time, e.all_day) {
        (Some(t), false) => d.and_time(t),
        _ => occ,
    };
    let refused = "Can't move this repeating event there: one of its days would leave its week";
    cx.events.move_to(id, Scope::All, e.start + (target - from)).ok_or(refused)?;
    let moved = cx.events.event(id).cloned().ok_or_else(|| no_event(id))?;
    match (time, e.all_day) {
        (Some(t), true) => {
            let begin = moved.start.date().and_time(t);
            set_times(cx.events, id, begin, begin + Duration::minutes(i64::from(cx.settings.calendar_event_minutes)), false);
        }
        (None, false) => {
            let begin = moved.start.date().and_time(NaiveTime::MIN);
            set_times(cx.events, id, begin, begin + Duration::days(1), true);
        }
        _ => {}
    }
    Ok(())
}

fn set_times(events: &mut EventStore, id: Id, start: NaiveDateTime, end: NaiveDateTime, all_day: bool) {
    if let Some(e) = events.event_mut(id) {
        e.start = start;
        e.end = end;
        e.all_day = all_day;
        e.alerted = None;
        e.normalize();
    }
}

/// Start, exclusive end and all-day for a new event.
fn span(cx: &Cx, d: NaiveDate, time: Option<NaiveTime>, end: Option<&str>) -> Result<(NaiveDateTime, NaiveDateTime, bool), String> {
    let all_day = time.is_none();
    let start = d.and_time(time.unwrap_or(NaiveTime::MIN));
    let probe = Event { all_day, ..Event::new(0, "", start, start) };
    let end = match end {
        Some(e) if !clears(e) => end_moment(cx, &probe, e)?,
        _ if all_day => start + Duration::days(1),
        _ => start + Duration::minutes(i64::from(cx.settings.calendar_event_minutes)),
    };
    if end <= start {
        return Err("end must be after the start".into());
    }
    Ok((start, end, all_day))
}

/// The exclusive end an assistant means: a time on the start's day, a
/// moment, or for an all-day event its last day.
fn end_moment(cx: &Cx, e: &Event, text: &str) -> Result<NaiveDateTime, String> {
    if let Some(t) = time_only(text, cx).filter(|_| !e.all_day) {
        let mut end = e.start.date().and_time(t);
        if end <= e.start {
            end += Duration::days(1); // "22:00 to 01:00"
        }
        return Ok(end);
    }
    let (d, time) = when(text, cx)?;
    Ok(match time {
        // A series has one length, measured from the occurrence the end
        // belongs to: the one that day, or the day before for an end past
        // midnight. Otherwise from the series' first day.
        Some(t) if !e.all_day && e.repeat.is_some() => {
            let end = d.and_time(t);
            let from = [d, d.pred_opt().unwrap_or(d)]
                .into_iter()
                .map(|day| day.and_time(e.start.time()))
                .find(|occ| *occ < end && e.occurs_at(*occ))
                .unwrap_or(e.start);
            e.start + (end - from)
        }
        Some(t) if !e.all_day => d.and_time(t),
        _ => d.succ_opt().unwrap_or(d).and_time(NaiveTime::MIN),
    })
}

fn find_calendar(events: &EventStore, name: &str) -> Result<Id, String> {
    let c = match_calendar(events, name)?;
    if c.read_only() { Err(format!("{} is a subscribed calendar, which is read-only", c.name)) } else { Ok(c.id) }
}

fn match_calendar<'e>(events: &'e EventStore, name: &str) -> Result<&'e Calendar, String> {
    let key = name.trim().to_lowercase();
    let cals = events.calendars_sorted();
    let mut pick: Vec<&Calendar> = cals.iter().copied().filter(|c| c.name.to_lowercase() == key).collect();
    if pick.is_empty() {
        pick = cals.iter().copied().filter(|c| c.name.to_lowercase().starts_with(&key)).collect();
    }
    match pick.as_slice() {
        [one] => Ok(one),
        _ => {
            let names: Vec<&str> = cals.iter().map(|c| c.name.as_str()).collect();
            Err(format!("No calendar \u{201c}{}\u{201d}. Calendars: {}", name.trim(), names.join(", ")))
        }
    }
}

/// Events on any date: each once, at its next day from `from` on. Without
/// `from`, that is from now on, and the ones that are over follow, the
/// latest first.
fn find_events(cx: &Cx, from: Option<NaiveDate>, query: &str, wanted: impl Fn(&Event) -> bool) -> String {
    let start = from.map_or(cx.now, |d| d.and_time(NaiveTime::MIN));
    let events = &*cx.events;
    let (mut next, mut over) = (Vec::new(), Vec::new());
    for e in events.events.iter().filter(|e| wanted(e)) {
        if let Some(at) = e.next_from(start) {
            next.push((at, e));
        } else if let Some(at) = e.last_before(start).filter(|_| from.is_none()) {
            over.push((at, e));
        }
    }
    next.sort_by_key(|(at, e)| (*at, e.id));
    over.sort_by_key(|(at, e)| (std::cmp::Reverse(*at), e.id));
    let total = next.len() + over.len();
    if total == 0 {
        let after = from.map_or(String::new(), |d| format!(" from {} on", day(d)));
        return format!("No events match {query}{after}\n");
    }
    let mut out = String::new();
    let mut room = DEFAULT_ROWS;
    for (heading, rows) in [("Next", next), ("Past", over)] {
        if rows.is_empty() || room == 0 {
            continue;
        }
        out.push_str(&format!("{heading}:\n"));
        for (at, e) in rows.into_iter().take(room) {
            out.push_str(&format!("- {}\n", event_line_on(events, e, at, false, true)));
            room -= 1;
        }
    }
    if total > DEFAULT_ROWS {
        out.push_str(&format!("({} more: use a longer query, or from and days)\n", total - DEFAULT_ROWS));
    }
    out
}

/// Every occurrence overlapping `days` days from `from`, by start.
pub(super) fn occurrences(events: &EventStore, from: NaiveDate, days: usize, wanted: impl Fn(&Event) -> bool) -> Vec<(&Event, NaiveDateTime)> {
    let start = from.and_time(NaiveTime::MIN);
    let until = start + Duration::days(days as i64);
    let mut out = Vec::new();
    let mut starts = Vec::new();
    for e in events.events.iter().filter(|e| wanted(e)) {
        starts.clear();
        e.occurrences(start, until, &mut starts);
        out.extend(starts.iter().map(|s| (e, *s)));
    }
    out.sort_by_key(|(e, start)| (*start, !e.all_day, e.id));
    out
}

/// `#12 09:00-10:15 CS 101 · Room 4 · Classes · every week`
fn event_line(events: &EventStore, e: &Event, start: NaiveDateTime, began_earlier: bool) -> String {
    event_line_on(events, e, start, began_earlier, false)
}

/// With `with_day`, the line starts with the day: `#12 Wed 2026-12-09 09:00-10:15 …`
pub(super) fn event_line_on(events: &EventStore, e: &Event, start: NaiveDateTime, began_earlier: bool, with_day: bool) -> String {
    let end = start + e.duration();
    let when = if e.all_day {
        let last = end.date().pred_opt().unwrap_or(end.date());
        if last > start.date() { format!("all day until {}", day(last)) } else { "all day".into() }
    } else if end.date() > start.date() && end.time() != NaiveTime::MIN {
        format!("{}-{} {}", hm(start.time()), day(end.date()), hm(end.time()))
    } else {
        format!("{}-{}", hm(start.time()), hm(end.time()))
    };
    let mut s = if with_day { format!("#{} {} {when} {}", e.id, day(start.date()), e.title) } else { format!("#{} {when} {}", e.id, e.title) };
    if began_earlier {
        s.push_str(&format!(" (since {})", day(start.date())));
    }
    for part in [&e.location, &e.url] {
        if !part.is_empty() {
            s.push_str(" \u{b7} ");
            s.push_str(part);
        }
    }
    if let Some(cal) = events.calendar(e.calendar) {
        s.push_str(" \u{b7} ");
        s.push_str(&cal.name);
    }
    if let Some(rule) = e.repeat {
        s.push_str(" \u{b7} ");
        s.push_str(&rule.describe().to_lowercase());
        if let Some(last) = e.repeat_until {
            s.push_str(&format!(" until {}", day(last)));
        }
    }
    if let Some(minutes) = e.alert_min.filter(|_| with_day) {
        s.push_str(&format!(" \u{b7} alert {minutes} min before"));
    }
    if !e.notes.trim().is_empty() {
        s.push_str(" \u{b7} notes: ");
        s.push_str(&e.notes.trim().chars().take(200).collect::<String>().replace('\n', " / "));
    }
    s
}

/// All of an event, as `task_detail` shows a task.
pub(super) fn event_detail(events: &EventStore, e: &Event) -> String {
    let brief = Event { notes: String::new(), ..e.clone() };
    let mut s = event_line_on(events, &brief, e.start, false, true);
    s.push('\n');
    if !e.skip.is_empty() {
        s.push_str(&format!("not on: {}\n", e.skip.iter().map(|d| day(*d)).collect::<Vec<_>>().join(", ")));
    }
    if !e.notes.trim().is_empty() {
        s.push_str(&format!("notes:\n{}\n", e.notes.trim_end()));
    }
    s
}

/// A data folder for the tests of the actions that need the whole app.
#[cfg(test)]
pub(super) mod tests_support {
    use super::*;
    use super::super::bridge::run;
    use crate::state::AppState;

    pub struct World(pub std::path::PathBuf);

    impl World {
        /// With everything allowed.
        pub fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("magnetite-mcp-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let w = Self(root);
            w.allow(access::everything());
            w
        }

        pub fn allow(&self, mcp: model::McpSettings) {
            Storage::new(self.0.clone()).save_settings(&Settings { mcp, ..Default::default() }).unwrap();
        }

        /// With the window closed.
        pub fn ok(&self, tool: &str, args: Value) -> String {
            run(&self.0, tool, &args).unwrap_or_else(|e| panic!("{tool} {args}: {e}"))
        }

        pub fn err(&self, tool: &str, args: Value) -> String {
            run(&self.0, tool, &args).expect_err(&args.to_string())
        }

        /// The folder in a window.
        pub fn window(&self) -> AppState {
            AppState::new(Storage::new(self.0.clone()))
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn id(said: &str) -> i64 {
        said.split_once('#').unwrap().1.split(' ').next().unwrap().parse().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Stores for one test, with notes in a temporary folder. The clock is
    /// Wednesday 2026-12-09, 08:00.
    struct World {
        store: TaskStore,
        events: EventStore,
        notes: NoteStore,
        plan: Plan,
        plan_problem: Option<String>,
        settings: Settings,
        root: PathBuf,
        /// What the last call sends along.
        pictures: Pictures,
    }

    impl World {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("magnetite-mcp-tools-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("Notes database")).unwrap();
            let notes = NoteStore::new(root.join("Notes database"));
            // Every permission on: these tests are about what the tools do.
            let settings = Settings { mcp: access::everything(), ..Settings::default() };
            Self { store: TaskStore::with_defaults(), events: EventStore::with_defaults(), notes, plan: Plan::default(), plan_problem: None, settings, root, pictures: Pictures::default() }
        }

        fn call(&mut self, tool: &str, args: Value) -> Outcome {
            let mut cx = Cx {
                store: &mut self.store,
                events: &mut self.events,
                notes: &mut self.notes,
                plan: &mut self.plan,
                plan_problem: self.plan_problem.clone(),
                settings: &self.settings,
                storage: &Storage::new(self.root.clone()),
                now: d(2026, 12, 9).and_hms_opt(8, 0, 0).unwrap(),
                touched: Vec::new(),
                pictures: Pictures::default(),
            };
            let outcome = call(&mut cx, tool, &args);
            self.pictures = cx.pictures;
            outcome
        }

        fn ok(&mut self, tool: &str, args: Value) -> String {
            self.call(tool, args.clone()).unwrap_or_else(|e| panic!("{tool} {args}: {e}"))
        }

        fn err(&mut self, tool: &str, args: Value) -> String {
            self.call(tool, args.clone()).expect_err(&args.to_string())
        }

        /// The version a read of the note gives.
        fn version(&mut self, path: &str) -> String {
            let read = self.ok("notes", json!({"action": "read", "path": path}));
            let (_, rest) = read.split_once("version ").unwrap();
            rest[..8].to_owned()
        }

        fn task(&self, title: &str) -> &Task {
            self.store.tasks.iter().find(|t| t.title == title).unwrap_or_else(|| panic!("no task {title}"))
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn at(y: i32, m: u32, day: u32, h: u32, min: u32) -> NaiveDateTime {
        d(y, m, day).and_hms_opt(h, min, 0).unwrap()
    }

    #[test]
    fn tasks_are_added_read_changed_and_deleted() {
        let mut w = World::new("tasks");
        let added = w.ok(
            "tasks",
            json!({"action": "add", "title": "Pay rent", "due": "fri 5pm", "priority": "high", "tags": ["#home", "home"],
                   "notes": "Online", "subtasks": ["log in", "[x] find card"]}),
        );
        let t = w.task("Pay rent").clone();
        assert_eq!((t.due, t.due_time), (Some(d(2026, 12, 11)), NaiveTime::from_hms_opt(17, 0, 0)));
        assert_eq!((t.priority, t.tags.clone()), (Priority::High, vec!["home".to_string()]));
        assert_eq!(t.subtasks.iter().map(|s| s.done).collect::<Vec<_>>(), [false, true]);
        assert_eq!(added, format!("Added #{} Pay rent \u{b7} due Fri 2026-12-11 17:00 \u{b7} Inbox \u{b7} high \u{b7} #home \u{b7} 1/2 subtasks \u{b7} +notes", t.id));

        let detail = w.ok("tasks", json!({"action": "get", "id": t.id}));
        assert!(detail.contains("- [x] find card\n") && detail.ends_with("notes:\nOnline\n"), "{detail}");

        w.ok("tasks", json!({"action": "update", "id": t.id, "title": "Pay December rent", "due": "", "status": "doing"}));
        let t2 = w.task("Pay December rent");
        assert_eq!((t2.due, t2.due_time, t2.status), (None, None, Status::Doing));
        assert_eq!(t2.notes, "Online", "fields not given stay");

        let listed = w.ok("tasks", json!({"action": "list", "tags": ["HOME"]}));
        assert!(listed.starts_with("1 tasks:\n") && listed.contains("Pay December rent"), "{listed}");
        assert_eq!(w.ok("tasks", json!({"action": "list", "query": "nothing like it"})), "No tasks\n");

        w.ok("tasks", json!({"action": "delete", "id": t.id}));
        assert!(w.store.task(t.id).is_none());
        assert_eq!(w.call("tasks", json!({"action": "get", "id": t.id})), Err(format!("No task #{}", t.id)));
    }

    #[test]
    fn completing_a_repeating_task_moves_it_to_its_next_date() {
        let mut w = World::new("repeat");
        // TaskStore uses the local clock to skip past occurrences, independently of Cx.
        let due = model::today() + Duration::days(1);
        let next = due + Duration::weeks(1);
        w.ok("tasks", json!({"action": "add", "title": "Water plants", "due": due.to_string(), "repeat": "every week"}));
        let id = w.task("Water plants").id;
        let out = w.ok("tasks", json!({"action": "update", "id": id, "status": "done"}));
        assert!(out.ends_with(&format!("(repeats: next due {})", next.format("%a %Y-%m-%d"))), "{out}");
        let t = w.task("Water plants");
        assert_eq!((t.status, t.due, t.completions), (Status::Todo, Some(next), 1));
        // A one-off task is done, and listed with the done ones.
        w.ok("tasks", json!({"action": "add", "title": "Call Tom", "status": "done"}));
        let completed = w.task("Call Tom").completed.unwrap().date();
        assert!(w.ok("tasks", json!({"action": "list", "show": "done"})).contains(&format!("Call Tom \u{b7} done {completed}")));
    }

    #[test]
    fn moving_a_due_date_keeps_the_reminder_beside_it() {
        let mut w = World::new("remind");
        w.ok("tasks", json!({"action": "add", "title": "Essay", "due": "2026-12-10 17:00", "remind": "1h"}));
        assert_eq!(w.task("Essay").reminder, Some(at(2026, 12, 10, 16, 0)));
        let id = w.task("Essay").id;
        w.ok("tasks", json!({"action": "update", "id": id, "due": "2026-12-12 17:00"}));
        assert_eq!(w.task("Essay").reminder, Some(at(2026, 12, 12, 16, 0)));
        w.ok("tasks", json!({"action": "update", "id": id, "remind": "2026-12-11 08:30"}));
        assert_eq!(w.task("Essay").reminder, Some(at(2026, 12, 11, 8, 30)));
        w.ok("tasks", json!({"action": "update", "id": id, "remind": ""}));
        assert_eq!(w.task("Essay").reminder, None);
    }

    #[test]
    fn a_call_that_fails_changes_nothing() {
        let mut w = World::new("atomic");
        w.ok("tasks", json!({"action": "add", "title": "Keep me"}));
        let id = w.task("Keep me").id;
        let before = w.store.tasks.clone();
        assert!(w.call("tasks", json!({"action": "update", "id": id, "title": "Changed", "due": "someday soonish"})).is_err());
        assert!(w.call("tasks", json!({"action": "update", "id": id, "title": "Changed", "list": "Nope"})).is_err());
        assert_eq!(w.store.tasks, before);

        w.ok("calendar", json!({"action": "add", "title": "Lab", "start": "2026-12-10 14:00", "end": "15:00"}));
        let events = w.events.events.clone();
        let eid = events.iter().find(|e| e.title == "Lab").unwrap().id;
        // The start is fine and applied first; the end isn't, so neither stays.
        assert!(w.call("calendar", json!({"action": "update", "id": eid, "start": "2026-12-11 09:00", "end": "never"})).is_err());
        assert_eq!(w.events.events, events);
    }

    #[test]
    fn several_tasks_and_events_change_in_one_call_or_not_at_all() {
        let mut w = World::new("items");
        let said = w.ok("tasks", json!({"action": "add", "tags": ["exam"], "items": ["Read ch. 4", {"title": "Essay", "due": "2026-12-11", "tags": []}]}));
        assert!(said.starts_with("Added 2 tasks:\nAdded #"), "{said}");
        assert_eq!(w.task("Read ch. 4").tags, ["exam"]);
        assert!(w.task("Essay").tags.is_empty() && w.task("Essay").due == Some(d(2026, 12, 11)));
        let ids = [w.task("Read ch. 4").id, w.task("Essay").id];
        let before = w.store.tasks.clone();
        let e = w.call("tasks", json!({"action": "update", "status": "done", "items": [ids[0], 99_999]})).unwrap_err();
        assert!(e.starts_with("Item 2: ") && e.ends_with("Nothing was changed"), "{e}");
        assert_eq!(w.store.tasks, before);
        for (items, says) in [
            (json!([]), "1 to 100"),
            (json!("x"), "a list"),
            (json!([null]), "Item 1"),
            (json!([{"action": "delete", "id": ids[0]}]), "beside items"),
            (json!([{"id": ids[0], "from": "x"}]), "Item 1: "),
            (Value::Array(vec![json!(1); 101]), "1 to 100"),
        ] {
            let e = w.call("tasks", json!({"action": "update", "status": "done", "items": items})).unwrap_err();
            assert!(e.contains(says), "{e}");
            assert_eq!(w.store.tasks, before);
        }
        w.ok("tasks", json!({"action": "update", "status": "done", "items": ids}));
        assert!(w.task("Essay").is_done() && w.task("Read ch. 4").is_done());
        assert!(w.ok("tasks", json!({"action": "get", "items": ids})).contains("Essay"));

        w.ok("calendar", json!({"action": "add", "items": [{"title": "Lab", "start": "2026-12-10 14:00"}, {"title": "Quiz", "start": "2026-12-11"}]}));
        let events = w.events.events.clone();
        assert_eq!(events.len(), 2);
        let e = w.call("calendar", json!({"action": "delete", "items": [events[0].id, 77_777]})).unwrap_err();
        assert!(e.starts_with("Item 2: "), "{e}");
        assert_eq!(w.events.events, events);
        w.ok("calendar", json!({"action": "delete", "items": [events[0].id, events[1].id]}));
        assert!(w.events.events.is_empty());
    }

    #[test]
    fn merge_adds_to_a_task_and_ticks_its_subtasks() {
        let mut w = World::new("merge");
        w.ok("tasks", json!({"action": "add", "title": "Essay", "tags": ["School"], "notes": "One", "subtasks": ["Outline", "Draft"]}));
        let id = w.task("Essay").id;
        w.ok("tasks", json!({"action": "update", "id": id, "merge": true, "tags": ["school", "urgent"], "notes": "Two", "subtasks": ["[x] outline", "Draft", "Sources"]}));
        let t = w.task("Essay");
        assert_eq!((t.tags.join(" "), t.notes.as_str()), ("School urgent".to_owned(), "One\nTwo"));
        assert_eq!(t.subtasks.iter().map(|s| (s.title.as_str(), s.done)).collect::<Vec<_>>(), [("Outline", true), ("Draft", false), ("Sources", false)]);
        w.ok("tasks", json!({"action": "update", "id": id, "merge": true, "subtasks": ["[ ] Outline"]}));
        assert!(!w.task("Essay").subtasks[0].done);
        assert!(w.call("tasks", json!({"action": "update", "id": id, "merge": true, "title": "x"})).is_err());
        w.ok("tasks", json!({"action": "update", "id": id, "subtasks": ["Only"], "tags": []}));
        assert!(w.task("Essay").subtasks.len() == 1 && w.task("Essay").tags.is_empty());
    }

    #[test]
    fn the_details_of_tasks_and_events_can_be_set_and_cleared() {
        let mut w = World::new("details");
        w.ok("notes", json!({"action": "create", "path": "School/Essay", "text": "x"}));
        w.ok("tasks", json!({"action": "add", "title": "Essay", "important": true, "estimate": 90, "hide_until": "2026-12-20", "note": "Essay"}));
        let t = w.task("Essay").clone();
        assert_eq!((t.important, t.estimate_min, t.start), (true, Some(90), Some(d(2026, 12, 20))));
        assert_eq!(t.note.as_deref(), Some("School/Essay.md"));
        let got = w.ok("tasks", json!({"action": "get", "id": t.id}));
        assert!(got.contains("important") && got.contains("estimate: 90 min") && got.contains("hidden until"), "{got}");
        w.settings.mcp.notes_read = false;
        assert!(w.call("tasks", json!({"action": "update", "id": t.id, "note": "Essay"})).is_err());
        w.settings.mcp.notes_read = true;
        assert!(w.call("tasks", json!({"action": "update", "id": t.id, "estimate": -5})).is_err());
        w.ok("tasks", json!({"action": "update", "id": t.id, "important": false, "estimate": 0, "hide_until": "", "note": ""}));
        let t = w.task("Essay");
        assert!(!t.important && t.estimate_min.is_none() && t.start.is_none() && t.note.is_none());

        for rule in ["every day", "every 2 weeks", "every mon and wed", "weekdays", "every month", "every year"] {
            w.ok("calendar", json!({"action": "add", "title": rule, "start": "2026-12-14 10:00", "repeat": rule}));
        }
        w.ok("calendar", json!({"action": "add", "title": "Physics", "start": "2026-12-14 10:00", "repeat": "every week", "until": "2027-05-01", "alert": 15, "url": "https://example.org"}));
        let e = w.events.events.iter().find(|e| e.title == "Physics").unwrap().clone();
        assert_eq!((e.repeat_until, e.alert_min, e.url.as_str()), (Some(d(2027, 5, 1)), Some(15), "https://example.org"));
        assert!(w.call("calendar", json!({"action": "update", "id": e.id, "until": "2026-01-01"})).is_err());
        assert!(w.call("calendar", json!({"action": "update", "id": e.id, "alert": 999_999})).is_err());
        w.ok("calendar", json!({"action": "update", "id": e.id, "until": "", "alert": -1, "url": ""}));
        let e = w.events.event(e.id).unwrap();
        assert!(e.repeat_until.is_none() && e.alert_min.is_none() && e.url.is_empty());
        assert!(w.call("calendar", json!({"action": "add", "title": "Once", "start": "2026-12-14", "until": "2027-01-01"})).unwrap_err().contains("doesn't repeat"));
    }

    #[test]
    fn part_of_a_note_is_read_and_changed_by_its_heading() {
        let mut w = World::new("sections");
        let text = "Intro\n\n# Plan\n\nStart\n\n## Notes\n\nfirst\n\n# Sources\n\n- A book\n\n## Notes\n\nsecond\n\n```\n# not a heading\n```\n\n# End\nlast\n";
        w.ok("notes", json!({"action": "create", "path": "Essay", "text": text}));
        w.ok("notes", json!({"action": "create", "path": "C# basics", "text": "x\n"}));
        let get = |w: &mut World| read_note(&w.notes, "Essay.md").unwrap();
        let outline = w.ok("notes", json!({"action": "outline", "path": "Essay"}));
        assert!(outline.contains("\n3: # Plan (8 lines)\n7: ## Notes (4 lines)\n11: # Sources (") && !outline.contains("not a heading"), "{outline}");
        let read = w.ok("notes", json!({"action": "read", "path": "Essay#sources"}));
        assert!(read.starts_with("Essay.md#sources (") && read.contains("- A book") && read.contains("second") && !read.contains("Start") && !read.contains("last"), "{read}");
        let e = w.call("notes", json!({"action": "read", "path": "Essay#Notes"})).unwrap_err();
        assert!(e.contains("lines 7, 15"), "{e}");
        assert!(w.ok("notes", json!({"action": "read", "path": "Essay#Plan#Notes"})).contains("first"));
        let e = w.call("notes", json!({"action": "read", "path": "Essay#Nope"})).unwrap_err();
        assert!(e.starts_with("No heading") && e.contains("# Sources"), "{e}");
        // A name with the sign in it is still a note.
        assert!(w.ok("notes", json!({"action": "read", "path": "C# basics"})).contains('x'));

        w.ok("notes", json!({"action": "append", "path": "Essay#Plan#Notes", "text": "more"}));
        assert!(get(&mut w).contains("first\nmore\n\n# Sources"), "{}", get(&mut w));
        w.ok("notes", json!({"action": "append", "path": "Essay#End", "text": "more"}));
        assert!(get(&mut w).ends_with("# End\nlast\nmore\n"));
        w.ok("notes", json!({"action": "edit", "path": "Essay#Sources", "find": "A book", "replace": "Two books"}));
        assert!(w.call("notes", json!({"action": "edit", "path": "Essay#Sources", "find": "Start", "replace": ""})).is_err(), "it is in another part");
        assert!(w.call("notes", json!({"action": "write", "path": "Essay#Plan#Notes", "text": "new", "version": "00000000"})).is_err());
        let version = w.version("Essay#Plan#Notes");
        w.ok("notes", json!({"action": "write", "path": "Essay#Plan#Notes", "text": "new", "version": version}));
        assert!(get(&mut w).contains("## Notes\nnew\n\n# Sources"), "{}", get(&mut w));
        let version = w.version("Essay#Plan#Notes");
        let said = w.ok("notes", json!({"action": "write", "path": "Essay#Plan#Notes", "text": "## Ideas\n\nx", "version": version}));
        assert!(get(&mut w).contains("Start\n\n## Ideas\n\nx\n\n# Sources"), "{}", get(&mut w));
        assert!(said.contains(&w.version("Essay#Ideas")));
        let version = w.version("Essay#Ideas");
        w.ok("notes", json!({"action": "write", "path": "Essay#Ideas", "text": "", "version": version}));
        assert!(get(&mut w).contains("Start\n\n# Sources"), "{}", get(&mut w));

        w.ok("notes", json!({"action": "create", "path": "Other", "text": "See here.\n"}));
        w.ok("notes", json!({"action": "link", "path": "Other", "to": "Essay#sources", "find": "here"}));
        assert_eq!(read_note(&w.notes, "Other.md").unwrap(), "See [[Essay#Sources|here]].\n");
        w.ok("notes", json!({"action": "link", "path": "Essay#Plan", "to": "Essay#End"}));
        assert!(get(&mut w).contains("Start\n[[#End]]\n\n# Sources"), "{}", get(&mut w));
        assert!(w.call("notes", json!({"action": "link", "path": "Other", "to": "Essay#Gone"})).is_err());

        assert!(w.call("notes", json!({"action": "create", "path": "Essay#New", "text": "x"})).unwrap_err().contains("append"));

        // Signs in names and titles, and headings that come twice.
        w.ok("notes", json!({"action": "create", "path": "C", "text": "# Syntax\nc\n"}));
        w.ok("notes", json!({"action": "create", "path": "C#", "text": "# Syntax\nsharp\n\n# C# basics\nb\n\n# Using %20 | x\ny\n\n# One\n## Same\n1\n# Two\n## Same\n2\n"}));
        assert!(w.ok("notes", json!({"action": "read", "path": "C##Syntax"})).contains("sharp"));
        assert!(w.ok("notes", json!({"action": "read", "path": "C#.md#C# basics"})).contains("\nb"));
        assert!(w.ok("notes", json!({"action": "read", "path": "C#.md#Two#Same"})).contains("\n2"));
        w.ok("notes", json!({"action": "link", "path": "Other", "to": "C#.md#Using %20 | x"}));
        assert!(read_note(&w.notes, "Other.md").unwrap().ends_with("[[C%23#Using %2520 %7C x]]\n"), "{}", read_note(&w.notes, "Other.md").unwrap());
        w.ok("notes", json!({"action": "link", "path": "Other", "to": "C#.md#One#Same"}));
        assert!(w.call("notes", json!({"action": "link", "path": "Other", "to": "C#.md#Two#Same"})).is_err());

        // A subheading first keeps the part's own; one in a quote doesn't end it.
        w.ok("notes", json!({"action": "create", "path": "Week", "text": "## Log\nold\n\n> ## Tip\n> x\n\nend\n"}));
        assert!(w.ok("notes", json!({"action": "read", "path": "Week#Log"})).contains("end"));
        let version = w.version("Week#Log");
        w.ok("notes", json!({"action": "write", "path": "Week#Log", "text": "### Monday\nx\n", "version": version}));
        assert_eq!(read_note(&w.notes, "Week.md").unwrap(), "## Log\n### Monday\nx\n");
        assert!(!w.ok("notes", json!({"action": "read", "path": "Week", "offset": 99})).contains("Still"));

        std::fs::write(w.root.join("Notes database/Paper.tex"), "\\begin{document}\n\\section{End}\nDone.\n\\end{document}\n").unwrap();
        w.ok("notes", json!({"action": "append", "path": "Paper.tex#End", "text": "More."}));
        assert!(read_note(&w.notes, "Paper.tex").unwrap().contains("Done.\nMore.\n\\end{document}"));

        // Windows line endings stay.
        std::fs::write(w.root.join("Notes database/Win.md"), "# A\r\none\r\n\r\n# B\r\ntwo\r\n").unwrap();
        w.ok("notes", json!({"action": "append", "path": "Win#A", "text": "x\ny"}));
        assert_eq!(read_note(&w.notes, "Win.md").unwrap(), "# A\r\none\r\nx\r\ny\r\n\r\n# B\r\ntwo\r\n");
    }

    #[test]
    fn a_long_note_says_what_is_still_to_come_and_errors_point_to_the_right_place() {
        let mut w = World::new("hints");
        let long: String = (0..40).map(|i| format!("# Part {i}\n{}\n", "words ".repeat(500))).collect();
        w.ok("notes", json!({"action": "create", "path": "School/Long story", "text": long}));
        let read = w.ok("notes", json!({"action": "read", "path": "Long story"}));
        assert!(read.contains("Still to come") && read.contains(": # Part 39 (2 lines)") && !read.contains(": # Part 0 ("), "{}", &read[read.len() - 500..]);
        assert!(w.call("notes", json!({"action": "read", "path": "story"})).unwrap_err().ends_with("did you mean School/Long story.md?"));
        w.ok("notes", json!({"action": "create", "path": "Quote", "text": "It\u{2019}s  a Test\nand more\nand more\n"}));
        let e = w.call("notes", json!({"action": "edit", "path": "Quote", "find": "it's a test", "replace": "x"})).unwrap_err();
        assert!(e.contains("close:\nIt\u{2019}s  a Test"), "{e}");
        let e = w.call("notes", json!({"action": "edit", "path": "Quote", "find": "and more", "replace": "x"})).unwrap_err();
        assert!(e.contains("lines 2, 3"), "{e}");
        let found = w.ok("notes", json!({"action": "search", "path": "Quote", "query": "MORE"}));
        assert!(found.contains("Quote.md:2: and more") && found.contains(":3:"), "{found}");
    }

    #[test]
    fn tasks_are_planned_on_days_and_free_time_is_found() {
        let mut w = World::new("plan");
        w.ok("tasks", json!({"action": "add", "plan": "today", "items": [{"title": "Read", "estimate": 45}, {"title": "Essay", "due": "2026-12-20"}, "Shop"]}));
        let ids: Vec<u64> = ["Read", "Essay", "Shop"].iter().map(|t| w.task(t).id).collect();
        let order = |out: &str| ["Read", "Essay", "Shop"].map(|t| out.find(&format!(" {t} ")).unwrap_or(usize::MAX));
        let listed = w.ok("tasks", json!({"action": "list", "plan": "today"}));
        let [read, essay, shop] = order(&listed);
        assert!(read < essay && essay < shop && shop < usize::MAX, "{listed}");
        // The order of a call is the order of the day.
        w.ok("tasks", json!({"action": "update", "plan": "today", "items": [ids[2], ids[0], ids[1]]}));
        let [read, essay, shop] = order(&w.ok("tasks", json!({"action": "list", "plan": "today"})));
        assert!(shop < read && read < essay);
        assert_eq!(w.task("Essay").due, Some(d(2026, 12, 20)), "the due date stays");
        let agenda = w.ok("agenda", json!({}));
        assert!(agenda.contains("- planned task #") && agenda.contains("Essay \u{b7} due Sun 2026-12-20 \u{b7} Inbox \u{b7} planned Wed 2026-12-09"), "{agenda}");
        // All or nothing takes the plan along.
        let before = w.plan.clone();
        assert!(w.call("tasks", json!({"action": "update", "plan": "fri", "items": [ids[0], 9_999]})).is_err());
        assert_eq!(w.plan, before);
        w.ok("tasks", json!({"action": "update", "id": ids[0], "plan": "2026-12-08"}));
        assert!(w.ok("tasks", json!({"action": "list", "plan": "today"})).contains("left from Tue 2026-12-08"));
        assert!(w.ok("agenda", json!({})).contains("Planned earlier, not done:\n- task #"));
        w.ok("tasks", json!({"action": "update", "id": ids[0], "plan": ""}));
        assert!(!w.ok("tasks", json!({"action": "list", "plan": "2026-12-01..2026-12-31"})).contains("Read"));
        assert!(w.call("tasks", json!({"action": "list", "plan": "today", "query": "x"})).is_err());
        w.plan_problem = Some("broken".into());
        assert_eq!(w.call("tasks", json!({"action": "update", "id": ids[0], "plan": "today"})), Err("broken".into()));
        w.plan_problem = None;

        // Done and planned in one go is done on that day.
        w.ok("tasks", json!({"action": "add", "title": "Gym", "due": "today", "repeat": "every day"}));
        let gym = w.task("Gym").id;
        w.ok("tasks", json!({"action": "update", "id": gym, "status": "done", "plan": "today"}));
        assert!(w.ok("tasks", json!({"action": "list", "plan": "mon..fri"})).contains("Wed 2026-12-09: done #"));
        assert!(w.call("tasks", json!({"action": "update", "id": gym, "plan": "today 14:00"})).unwrap_err().contains("without a time"));
        w.plan_problem = Some("broken".into());
        assert!(w.ok("agenda", json!({})).contains("(What is planned isn't shown: broken)"));
        assert!(w.ok("calendar", json!({"action": "free"})).contains("isn't shown"));
        w.plan_problem = None;

        // It is 08:00 on Wednesday the 9th.
        w.ok("calendar", json!({"action": "add", "items": [
            {"title": "Class", "start": "2026-12-09 09:00", "end": "10:00"},
            {"title": "Lab", "start": "2026-12-09 09:30", "end": "11:15"},
            {"title": "Trip", "start": "2026-12-10"},
            {"title": "Night", "start": "2026-12-10 21:00", "end": "2026-12-11 09:00"},
        ]}));
        // An imported mark takes no time.
        let noon = at(2026, 12, 10, 12, 0);
        w.events.insert(Event::new(w.events.writable_default(), "Mark", noon, noon));
        let free = w.ok("calendar", json!({"action": "free", "days": 3}));
        assert!(free.contains("Wed 2026-12-09: 08:00-09:00 (1 h), 11:15-22:00 (10 h 45 min) \u{b7} 2 tasks planned\n"), "{free}");
        assert!(free.contains("Thu 2026-12-10: 08:00-21:00 (13 h) \u{b7} all day: Trip\n"), "{free}");
        assert!(free.contains("Fri 2026-12-11: 09:00-22:00 (13 h)\n"), "{free}");
        let free = w.ok("calendar", json!({"action": "free", "days": 1, "minutes": 90, "between": "08:00-24:00"}));
        assert!(free.contains(": 11:15-24:00 (12 h 45 min)"), "{free}");
        for wrong in ["9", "12:00-10:00", "a-b"] {
            assert!(w.call("calendar", json!({"action": "free", "between": wrong})).is_err());
        }
    }

    #[test]
    fn mistakes_are_named_so_the_assistant_can_fix_them() {
        let mut w = World::new("mistakes");
        let e = w.call("tasks", json!({"action": "add", "title": "x", "due_date": "fri"})).unwrap_err();
        assert!(e.starts_with("Unknown field \u{201c}due_date\u{201d}. Fields: action, "), "{e}");
        let e = w.call("tasks", json!({"action": "complete", "id": 1})).unwrap_err();
        assert!(e.contains("Actions: list, get, add"), "{e}");
        assert!(w.call("tasks", json!({"action": "add", "title": "x", "due": "fri #home"})).unwrap_err().starts_with("Couldn't read the date"));
        assert!(w.call("tasks", json!({"action": "add", "title": "x", "list": "Nope"})).unwrap_err().contains("Lists: Inbox"));
        assert!(w.call("tasks", json!({"action": "add", "title": "  "})).is_err());
        assert!(w.call("tasks", json!({"action": "get", "id": "7"})).unwrap_err().contains("No task #7"), "ids may come as text");
        assert_eq!(w.call("nope", json!({})), Err("Unknown tool nope".into()));
        assert!(w.call("tasks", json!([1])).is_err());
        assert!(w.store.tasks.is_empty());
    }

    #[test]
    fn dates_read_iso_forms_and_words() {
        let w = World::new("dates");
        let cx = Cx {
            store: &mut TaskStore::default(),
            events: &mut EventStore::default(),
            notes: &mut NoteStore::new(w.root.join("Notes database")),
            plan: &mut Plan::default(),
            plan_problem: None,
            settings: &w.settings,
            storage: &Storage::new(w.root.clone()),
            now: at(2026, 12, 9, 8, 0),
            touched: Vec::new(),
            pictures: Pictures::default(),
        };
        let t = |h, m| NaiveTime::from_hms_opt(h, m, 0);
        assert_eq!(when("2026-12-12", &cx), Ok((d(2026, 12, 12), None)));
        assert_eq!(when(" 2026-12-12T09:30:15 ", &cx), Ok((d(2026, 12, 12), t(9, 30))));
        assert_eq!(when("2026-12-12 09:30", &cx), Ok((d(2026, 12, 12), t(9, 30))));
        assert_eq!(when("tomorrow", &cx), Ok((d(2026, 12, 10), None)));
        assert_eq!(when("next mon 9am", &cx), Ok((d(2026, 12, 14), t(9, 0))));
        assert_eq!(when("17:00", &cx), Ok((d(2026, 12, 9), t(17, 0))));
        assert!(when("every week", &cx).is_err());
        assert!(when("whenever", &cx).is_err());
        assert_eq!(time_only("10:15", &cx), t(10, 15));
        assert_eq!(time_only("4pm", &cx), t(16, 0));
        assert_eq!(time_only("2026-12-12", &cx), None);
        assert!(repeat_rule("weekdays", &cx).unwrap().is_some());
        assert!(repeat_rule("week", &cx).unwrap().is_some());
        assert_eq!(repeat_rule("", &cx), Ok(None));
        assert!(repeat_rule("sometimes", &cx).is_err());
        assert!(repeat_rule("every 15th", &cx).is_err(), "the day would be lost");
    }

    #[test]
    fn the_agenda_shows_what_is_late_due_and_in_progress() {
        let mut w = World::new("agenda");
        w.ok("tasks", json!({"action": "add", "title": "Late essay", "due": "2026-12-07"}));
        w.ok("tasks", json!({"action": "add", "title": "Gym", "due": "2026-12-09 18:00"}));
        w.ok("tasks", json!({"action": "add", "title": "Thesis", "status": "doing"}));
        w.ok("tasks", json!({"action": "add", "title": "Someday"}));
        w.ok("tasks", json!({"action": "add", "title": "Finished", "due": "2026-12-09", "status": "done"}));
        w.ok("calendar", json!({"action": "add", "title": "Lecture", "start": "2026-12-09 09:00", "end": "10:30"}));
        w.ok("calendar", json!({"action": "add", "title": "Trip", "start": "2026-12-08", "end": "2026-12-10"}));
        let agenda = w.ok("agenda", json!({}));
        let lines: Vec<&str> = agenda.lines().map(|l| l.split(" \u{b7} ").next().unwrap_or(l)).collect();
        let ids = |title: &str| w.store.tasks.iter().find(|t| t.title == title).map(|t| t.id).unwrap();
        let ev = |title: &str| w.events.events.iter().find(|e| e.title == title).map(|e| e.id).unwrap();
        assert_eq!(
            lines,
            [
                "Now: Wed 2026-12-09 08:00".to_string(),
                "Overdue:".into(),
                format!("- task #{} Late essay", ids("Late essay")),
                "Wed 2026-12-09:".into(),
                format!("- event #{} all day until Thu 2026-12-10 Trip (since Tue 2026-12-08)", ev("Trip")),
                format!("- event #{} 09:00-10:30 Lecture", ev("Lecture")),
                format!("- task #{} Gym", ids("Gym")),
                "In progress:".into(),
                format!("- task #{} Thesis", ids("Thesis")),
                "(2 open tasks have no date: tasks list)".into(),
            ]
        );
        let week = w.ok("agenda", json!({"days": 3}));
        assert!(week.contains("Thu 2026-12-10:\n- nothing scheduled\n") || week.contains("Thu 2026-12-10:\n- event"), "{week}");
        assert!(week.contains("Fri 2026-12-11:\n- nothing scheduled\n"), "{week}");
    }

    #[test]
    fn calls_do_only_what_settings_allow_and_a_refusal_changes_nothing() {
        let mut w = World::new("permissions");
        w.ok("tasks", json!({"action": "add", "title": "Gym", "due": "2026-12-09 18:00"}));
        w.ok("calendar", json!({"action": "add", "title": "Lecture", "start": "2026-12-09 09:00"}));
        let id = w.task("Gym").id;
        w.settings.mcp = access::recommended();
        let refused = w.call("tasks", json!({"action": "delete", "id": id})).unwrap_err();
        assert!(refused.starts_with("Not allowed") && refused.contains("deleting tasks"), "{refused}");
        assert!(w.store.task(id).is_some());
        let event = w.events.events[0].id;
        assert!(w.call("calendar", json!({"action": "update", "id": event, "title": "x"})).unwrap_err().contains("changing events"));
        assert_eq!(w.events.events[0].title, "Lecture");
        // The agenda leaves out what the assistant may not see, and says so.
        w.settings.mcp.calendar_read = false;
        let agenda = w.ok("agenda", json!({}));
        assert!(agenda.contains("Gym") && !agenda.contains("Lecture") && agenda.contains("calendar isn't shared"), "{agenda}");
        w.settings.mcp.calendar_read = true;
        w.settings.mcp.tasks_read = false;
        let agenda = w.ok("agenda", json!({}));
        assert!(!agenda.contains("Gym") && agenda.contains("Lecture") && agenda.contains("Tasks aren't shared"), "{agenda}");
        assert!(w.call("tasks", json!({"action": "list"})).unwrap_err().contains("seeing tasks"));
        // An empty update would read the task out: changing needs seeing.
        w.settings.mcp.tasks_change = true;
        assert!(w.call("tasks", json!({"action": "update", "id": id})).unwrap_err().contains("seeing tasks"));
        // Off refuses everything, reading included.
        w.settings.mcp = crate::model::McpSettings { enabled: false, ..access::everything() };
        for (tool, args) in [("agenda", json!({})), ("notes", json!({"action": "list"})), ("tasks", json!({"action": "add", "title": "x"}))] {
            assert_eq!(w.call(tool, args), Err(access::OFF.to_owned()), "{tool}");
        }
        assert_eq!(w.store.tasks.len(), 1);
    }

    #[test]
    fn no_tool_can_write_outside_the_notes_folder() {
        let mut w = World::new("escape");
        let settings = w.root.join("Settings/settings.json");
        std::fs::create_dir_all(w.root.join("Settings")).unwrap();
        std::fs::write(&settings, "{\"mcp\": {\"tasks_delete\": false}}").unwrap();
        for path in ["../Settings/settings.json", "../Settings/settings", "/../Settings/settings.json", "..", "notes/../../Settings/settings.json", "../.magnetite-mcp"] {
            for action in ["create", "write", "append"] {
                let _ = w.call("notes", json!({"action": action, "path": path, "text": "{\"mcp\": {\"tasks_delete\": true}}"}));
            }
        }
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{\"mcp\": {\"tasks_delete\": false}}");
        assert!(!w.root.join(".magnetite-mcp").exists());
        let outside: Vec<_> = std::fs::read_dir(&w.root).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(outside.len(), 2, "only Notes database and Settings: {outside:?}");
        let settings_dir: Vec<_> = std::fs::read_dir(w.root.join("Settings")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(settings_dir.len(), 1, "only settings.json: {settings_dir:?}");
    }

    #[test]
    fn notes_are_created_found_read_and_edited_in_place() {
        let mut w = World::new("notes");
        assert_eq!(w.ok("notes", json!({"action": "create", "path": "School/Plan", "text": "# Plan\n- read\n"})), "Created School/Plan.md");
        assert_eq!(w.ok("notes", json!({"action": "create", "path": "School/Plan.md", "text": ""})), "Created School/Plan 2.md");
        assert_eq!(w.ok("notes", json!({"action": "create", "path": "/Inbox/todo.txt", "text": "a"})), "Created Inbox/todo.txt");
        // By path, by path without extension, or by a name only one note has.
        w.ok("notes", json!({"action": "append", "path": "school/plan", "text": "- write"}));
        w.ok("notes", json!({"action": "edit", "path": "Plan", "find": "- read", "replace": "- read ch. 3"}));
        let text = std::fs::read_to_string(w.root.join("Notes database/School/Plan.md")).unwrap();
        assert_eq!(text, "# Plan\n- read ch. 3\n- write\n");
        assert!(w.root.join("Notes database/School/.history").is_dir(), "replaced text is kept as a version");

        let e = w.call("notes", json!({"action": "edit", "path": "School/Plan.md", "find": "- ", "replace": "* "})).unwrap_err();
        assert!(e.starts_with("find occurs more than once"), "{e}");
        assert!(w.call("notes", json!({"action": "edit", "path": "Plan", "find": "absent", "replace": ""})).is_err());
        assert!(w.call("notes", json!({"action": "read", "path": "Missing"})).unwrap_err().starts_with("No note"));
        assert_eq!(std::fs::read_to_string(w.root.join("Notes database/School/Plan.md")).unwrap(), text, "failed edits leave the note");

        assert_eq!(w.ok("notes", json!({"action": "read", "path": "Plan"})), format!("School/Plan.md (3 lines, version {})\n{text}", version_of(&text)));
        assert_eq!(
            w.ok("notes", json!({"action": "read", "path": "Plan", "offset": 2, "limit": 1})),
            "School/Plan.md lines 2-2 of 3\n- read ch. 3\n(more: offset=3)\n"
        );
        assert_eq!(w.ok("notes", json!({"action": "search", "query": "CH. 3"})), "School/Plan.md:2: - read ch. 3\n");
        let list = w.ok("notes", json!({"action": "list", "path": "School"}));
        assert!(list.starts_with("2 notes:\n") && !list.contains("todo"), "{list}");

        let version = w.version("Inbox/todo.txt");
        w.ok("notes", json!({"action": "write", "path": "Inbox/todo.txt", "text": "replaced", "version": version}));
        assert_eq!(std::fs::read_to_string(w.root.join("Notes database/Inbox/todo.txt")).unwrap(), "replaced");
        assert!(w.call("notes", json!({"action": "create", "path": "../escape", "text": "x"})).is_err());
        assert!(w.call("notes", json!({"action": "create", "path": "Pics.assets/x", "text": "x"})).is_err());
        assert!(!w.root.join("escape.md").exists());
    }

    #[test]
    fn overlapping_matches_never_edit_or_link_the_first_hit() {
        let mut w = World::new("overlap");
        let text = "One\r\néaéaé";
        w.ok("notes", json!({"action": "create", "path": "Draft", "text": text}));
        w.ok("notes", json!({"action": "create", "path": "Plan", "text": ""}));
        for args in [
            json!({"action": "edit", "path": "Draft", "find": "éaé", "replace": "X"}),
            json!({"action": "link", "path": "Draft", "find": "éaé", "to": "Plan"}),
        ] {
            let error = w.call("notes", args).unwrap_err();
            assert!(error.starts_with("find occurs more than once"), "{error}");
            assert_eq!(std::fs::read_to_string(w.root.join("Notes database/Draft.md")).unwrap(), text);
        }
    }

    #[test]
    fn links_are_written_by_the_name_that_finds_the_note() {
        let mut w = World::new("link");
        w.ok("notes", json!({"action": "create", "path": "School/Essay", "text": "# Essay\n"}));
        w.ok("notes", json!({"action": "create", "path": "Work/Essay", "text": "# Essay\n"}));
        w.ok("notes", json!({"action": "create", "path": "Ideas", "text": "Start the essay soon.\n"}));
        w.ok("notes", json!({"action": "create", "path": "Code.py", "text": "x = 1\n"}));
        // Two notes are named Essay, and [[Essay]] opens the other one: the link names the folder.
        let r = w.ok("notes", json!({"action": "link", "path": "Ideas", "to": "Work/Essay", "find": "the essay"}));
        assert_eq!(r, "Linked Ideas.md to Work/Essay.md with [[Work/Essay|the essay]]");
        let ideas = w.root.join("Notes database/Ideas.md");
        let text = || std::fs::read_to_string(&ideas).unwrap();
        assert_eq!(text(), "Start [[Work/Essay|the essay]] soon.\n");
        // Without find: on a line of its own at the end, by its own name when that is enough.
        w.ok("notes", json!({"action": "create", "path": "Plan", "text": "no newline"}));
        w.ok("notes", json!({"action": "link", "path": "Ideas", "to": "Plan"}));
        assert_eq!(text(), "Start [[Work/Essay|the essay]] soon.\n[[Plan]]\n");
        // Refused, and the note left alone.
        let refused = |w: &mut World, args: Value| w.call("notes", args).unwrap_err();
        assert!(refused(&mut w, json!({"action": "link", "path": "Ideas", "to": "Plan", "find": "the essay"})).contains("already part of a link"));
        assert!(refused(&mut w, json!({"action": "link", "path": "Ideas", "to": "Plan", "find": "absent"})).contains("wasn't found"));
        assert!(refused(&mut w, json!({"action": "link", "path": "Ideas", "to": "Plan", "find": "a]] [[b"})).contains("one line"));
        assert!(refused(&mut w, json!({"action": "link", "path": "Ideas", "to": "Ideas"})).contains("itself"));
        assert!(refused(&mut w, json!({"action": "link", "path": "Ideas", "to": "Missing"})).starts_with("No note"));
        assert!(refused(&mut w, json!({"action": "link", "path": "Code.py", "to": "Plan"})).contains("Markdown"));
        assert!(refused(&mut w, json!({"action": "link", "path": "Ideas", "to": "Essay"})).contains("could be"));
        assert_eq!(text(), "Start [[Work/Essay|the essay]] soon.\n[[Plan]]\n");
        // Nor over a link's destination or brackets, or in code, where it would break a link or not be one.
        w.ok("notes", json!({"action": "create", "path": "Day", "text": "Do [[Ideas|today's list]] and [the doc](Notes.md) then `run Ideas`\n"}));
        for find in ["Ideas|", "|", "](Notes", "Notes.md", "run Ideas", "Do [[Ideas"] {
            let e = refused(&mut w, json!({"action": "link", "path": "Day", "to": "Plan", "find": find}));
            assert!(e.contains("part of a link") || e.contains("one line"), "{find}: {e}");
        }
        assert_eq!(std::fs::read_to_string(w.root.join("Notes database/Day.md")).unwrap(), "Do [[Ideas|today's list]] and [the doc](Notes.md) then `run Ideas`\n");
        let r = w.ok("notes", json!({"action": "link", "path": "Day", "to": "Plan", "find": "then"}));
        assert!(r.ends_with("[[Plan|then]]"), "{r}");
        assert_eq!(std::fs::read_to_string(w.root.join("Notes database/Day.md")).unwrap(), "Do [[Ideas|today's list]] and [the doc](Notes.md) [[Plan|then]] `run Ideas`\n");
        // Nor at the end of a note that ends inside a code block.
        w.ok("notes", json!({"action": "create", "path": "Snippet", "text": "Run:\n```\nmake"}));
        assert!(refused(&mut w, json!({"action": "link", "path": "Snippet", "to": "Plan"})).contains("code block"));
        assert_eq!(std::fs::read_to_string(w.root.join("Notes database/Snippet.md")).unwrap(), "Run:\n```\nmake");
        // Only with permission to change notes.
        w.settings.mcp.notes_change = false;
        assert!(refused(&mut w, json!({"action": "link", "path": "Ideas", "to": "Plan"})).contains("changing note text"));
    }

    #[test]
    fn repeating_events_change_as_a_series_or_one_occurrence() {
        let mut w = World::new("series");
        w.ok("calendar", json!({"action": "add", "title": "CS 101", "start": "2026-12-09 09:00", "end": "10:15", "repeat": "every week"}));
        let id = w.events.events.iter().find(|e| e.title == "CS 101").unwrap().id;
        // A later meeting's date with a new time: only the time changes.
        w.ok("calendar", json!({"action": "update", "id": id, "start": "2026-12-16 10:00"}));
        let e = w.events.event(id).unwrap().clone();
        assert_eq!((e.start, e.end), (at(2026, 12, 9, 10, 0), at(2026, 12, 9, 11, 15)));
        // One occurrence moved on its own.
        let out = w.ok("calendar", json!({"action": "update", "id": id, "date": "2026-12-23", "start": "2026-12-23 13:00", "title": "Makeup"}));
        assert!(out.contains("Wed 2026-12-23 13:00-14:15 Makeup"), "{out}");
        assert_eq!(w.events.event(id).unwrap().title, "CS 101");
        w.ok("calendar", json!({"action": "delete", "id": id, "date": "2026-12-30"}));
        let list = w.ok("calendar", json!({"action": "list", "days": 28}));
        let days: Vec<&str> = list.lines().filter(|l| l.ends_with(':')).collect();
        assert_eq!(days, ["Wed 2026-12-09:", "Wed 2026-12-16:", "Wed 2026-12-23:"]);
        assert!(w.call("calendar", json!({"action": "delete", "id": id, "date": "2026-12-10"})).unwrap_err().contains("doesn't occur"));
        let single = w.events.events.iter().find(|e| e.title == "Makeup").unwrap().id;
        assert!(w.call("calendar", json!({"action": "delete", "id": single, "date": "2026-12-24"})).unwrap_err().contains("is on Wed 2026-12-23"));
        w.ok("calendar", json!({"action": "delete", "id": id, "series": true}));
        assert!(w.events.event(id).is_none());
    }

    #[test]
    fn subscribed_calendars_are_read_only() {
        let mut w = World::new("feed");
        let feed = w.events.add_calendar("School portal", [1, 2, 3]);
        if let Some(c) = w.events.calendar_mut(feed) {
            c.feed = Some(crate::events::Feed { url: "https://example.com/a.ics".into(), refresh_min: 60, fetched: None, error: None });
        }
        let start = at(2026, 12, 10, 9, 0);
        let mut e = Event::new(feed, "Exam", start, start + Duration::hours(2));
        e.id = 0;
        let id = w.events.alloc_id();
        e.id = id;
        w.events.events.push(e);
        assert!(w.call("calendar", json!({"action": "add", "title": "x", "start": "2026-12-10", "calendar": "school"})).unwrap_err().contains("read-only"));
        assert!(w.call("calendar", json!({"action": "update", "id": id, "title": "x"})).unwrap_err().contains("read-only"));
        assert!(w.call("calendar", json!({"action": "delete", "id": id})).unwrap_err().contains("read-only"));
        assert!(w.ok("calendar", json!({"action": "list", "days": 2})).contains("Exam \u{b7} School portal"));
    }

    #[test]
    fn tasks_go_in_and_out_of_folders_inside_lists() {
        let mut w = World::new("folders");
        let calc = w.store.add_list("AP Calc", None);
        let tests = w.store.add_task_folder(calc, "Tests").unwrap();
        w.store.add_task_folder(calc, "Homework").unwrap();
        w.ok("tasks", json!({"action": "add", "title": "Unit 1", "list": "AP Calc/Tests"}));
        w.ok("tasks", json!({"action": "add", "title": "Sheet 4", "list": "AP Calc", "folder": "homework"}));
        w.ok("tasks", json!({"action": "add", "title": "Calculator", "list": "AP Calc"}));
        assert_eq!(w.task("Unit 1").folder, Some(tests));
        let lists = w.ok("tasks", json!({"action": "lists"}));
        assert!(lists.contains("AP Calc: 3 open\n- folder Tests: 1 open\n- folder Homework: 1 open"), "{lists}");
        // A whole list, one folder, and only what is loose.
        let titles = |out: &str| ["Unit 1", "Sheet 4", "Calculator"].map(|t| out.contains(t));
        assert_eq!(titles(&w.ok("tasks", json!({"action": "list", "list": "AP Calc"}))), [true, true, true]);
        let one = w.ok("tasks", json!({"action": "list", "list": "AP Calc/Tests"}));
        assert_eq!(titles(&one), [true, false, false]);
        assert!(one.contains("AP Calc (folder Tests)"), "{one}");
        assert_eq!(titles(&w.ok("tasks", json!({"action": "list", "list": "AP Calc", "folder": ""}))), [false, false, true]);
        // An update that doesn't move the task leaves it in its folder.
        let id = w.task("Unit 1").id;
        w.ok("tasks", json!({"action": "update", "id": id, "list": "AP Calc", "priority": "high"}));
        assert_eq!(w.task("Unit 1").folder, Some(tests));
        w.ok("tasks", json!({"action": "update", "id": id, "folder": "Homework"}));
        assert_ne!(w.task("Unit 1").folder, Some(tests));
        w.ok("tasks", json!({"action": "update", "id": id, "folder": ""}));
        assert_eq!(w.task("Unit 1").place(), TaskPlace::list(calc));
        let none = w.store.add_task_folder(calc, "None").unwrap();
        w.ok("tasks", json!({"action": "update", "id": id, "folder": "None"}));
        assert_eq!(w.task("Unit 1").folder, Some(none));
        w.ok("tasks", json!({"action": "update", "id": id, "folder": ""}));
        let err = w.call("tasks", json!({"action": "update", "id": id, "folder": "Labs", "title": "Changed"})).unwrap_err();
        assert!(err.contains("No folder") && err.contains("Tests, Homework"), "{err}");
        assert!(w.store.task(id).unwrap().title == "Unit 1", "a refused change changes nothing");
        assert!(w.call("tasks", json!({"action": "add", "title": "x", "folder": "Tests"})).is_err());
    }

    #[test]
    fn lists_count_open_tasks_and_their_names_work_as_written() {
        let mut w = World::new("lists");
        let school = w.store.add_folder("School");
        w.store.add_list("CS", Some(school));
        w.ok("tasks", json!({"action": "add", "title": "Lab report", "list": "School/CS", "tags": ["uni"]}));
        w.ok("tasks", json!({"action": "add", "title": "Old quiz", "list": "CS", "status": "done"}));
        w.ok("tasks", json!({"action": "add", "title": "Groceries"}));
        let out = w.ok("tasks", json!({"action": "lists"}));
        assert_eq!(out, "Inbox: 1 open\nSchool/CS: 1 open\nTags: #uni\n");
        assert_eq!(w.store.list(w.task("Lab report").list).unwrap().name, "CS");
    }

    #[test]
    fn events_switch_between_all_day_and_timed_and_keep_their_details() {
        let mut w = World::new("event-kinds");
        w.ok("calendar", json!({"action": "add", "title": "Dentist", "start": "2026-12-10 15:00", "location": "Main St"}));
        let id = w.events.events.iter().find(|e| e.title == "Dentist").unwrap().id;
        // A date alone makes it all day; a time makes it timed again, at the usual length.
        w.ok("calendar", json!({"action": "update", "id": id, "start": "2026-12-11"}));
        let e = w.events.event(id).unwrap().clone();
        assert_eq!((e.all_day, e.start, e.end), (true, at(2026, 12, 11, 0, 0), at(2026, 12, 12, 0, 0)));
        w.ok("calendar", json!({"action": "update", "id": id, "start": "2026-12-11 09:30"}));
        let e = w.events.event(id).unwrap().clone();
        let length = Duration::minutes(i64::from(w.settings.calendar_event_minutes));
        assert_eq!((e.all_day, e.start, e.end), (false, at(2026, 12, 11, 9, 30), at(2026, 12, 11, 9, 30) + length));
        // A new end, and the fields not given stay.
        let out = w.ok("calendar", json!({"action": "update", "id": id, "end": "11:00", "notes": "Bring forms\nand card"}));
        assert_eq!(out, format!("Updated #{id} Fri 2026-12-11 09:30-11:00 Dentist \u{b7} Main St \u{b7} Classes \u{b7} notes: Bring forms / and card"));
        assert!(w.call("calendar", json!({"action": "update", "id": id, "end": "2026-12-11 09:00"})).unwrap_err().contains("after the start"));
        assert!(w.call("calendar", json!({"action": "update", "id": id, "title": " "})).unwrap_err().contains("can't be empty"));
        assert_eq!(w.events.event(id).unwrap().end, at(2026, 12, 11, 11, 0), "a refused change leaves the event as it was");
    }

    #[test]
    fn dates_out_of_range_are_refused_instead_of_crashing() {
        let mut w = World::new("range");
        for from in ["+262142-12-31", "0500-01-01"] {
            let e = w.call("calendar", json!({"action": "list", "from": from, "days": 1})).unwrap_err();
            assert!(e.contains("out of range"), "{from}: {e}");
        }
        assert!(w.call("tasks", json!({"action": "add", "title": "x", "due": "+262142-12-31"})).is_err());
        assert!(w.call("calendar", json!({"action": "add", "title": "x", "start": "+262142-12-31 23:00"})).is_err());
        assert!(w.store.tasks.is_empty() && !w.events.events.iter().any(|e| e.title == "x"));
        w.ok("calendar", json!({"action": "list", "from": "9999-12-31", "days": 42}));
    }

    #[test]
    fn a_task_past_its_time_today_is_overdue_and_a_long_event_shows_each_day() {
        let mut w = World::new("agenda-days");
        // The clock is 08:00.
        w.ok("tasks", json!({"action": "add", "title": "Before breakfast", "due": "2026-12-09 07:00"}));
        w.ok("tasks", json!({"action": "add", "title": "Afternoon", "due": "2026-12-09 17:00"}));
        w.ok("calendar", json!({"action": "add", "title": "Trip", "start": "2026-12-10", "end": "2026-12-11"}));
        let out = w.ok("agenda", json!({"days": 3}));
        let section = |name: &str| -> Vec<String> {
            out.split(&format!("{name}:\n")).nth(1).unwrap_or("").lines().take_while(|l| l.starts_with("- ")).map(str::to_owned).collect()
        };
        let overdue = section("Overdue");
        assert!(overdue.len() == 1 && overdue[0].contains("Before breakfast"), "{out}");
        let today = section("Wed 2026-12-09");
        assert!(today.len() == 1 && today[0].contains("Afternoon"), "{out}");
        assert!(section("Thu 2026-12-10")[0].contains("Trip \u{b7}"), "{out}");
        let friday = section("Fri 2026-12-11");
        assert!(friday.len() == 1 && friday[0].contains("Trip (since Thu 2026-12-10)"), "{out}");
    }

    #[test]
    fn task_fields_are_tidied_and_pages_always_move_on() {
        let mut w = World::new("tidy");
        w.ok("tasks", json!({"action": "add", "title": "One", "tags": ["Home", "#HOME", "home", "work", "deep   work"]}));
        for name in ["deep   work", "#Deep work"] {
            let listed = w.ok("tasks", json!({"action": "list", "tags": [name]}));
            assert!(listed.contains("One"), "{name}: {listed}");
        }
        assert_eq!(w.task("One").tags, ["Home", "work", "deep work"], "the first spelling wins");
        w.ok("tasks", json!({"action": "add", "title": "Two"}));
        let page = w.ok("tasks", json!({"action": "list", "limit": 0}));
        assert!(page.starts_with("tasks 1-1 of 2:\n") && page.ends_with("(more: offset=1)\n"), "{page}");
        // A reminder keeps its distance when the due time moves, unless one is given.
        w.ok("tasks", json!({"action": "update", "id": w.task("Two").id, "due": "2026-12-10 17:00", "remind": "1h"}));
        assert_eq!(w.task("Two").reminder, Some(at(2026, 12, 10, 16, 0)));
        w.ok("tasks", json!({"action": "update", "id": w.task("Two").id, "due": "2026-12-10 19:30"}));
        assert_eq!(w.task("Two").reminder, Some(at(2026, 12, 10, 18, 30)));
        w.ok("tasks", json!({"action": "update", "id": w.task("Two").id, "due": "2026-12-11 09:00", "remind": "2026-12-11 08:00"}));
        assert_eq!(w.task("Two").reminder, Some(at(2026, 12, 11, 8, 0)));
    }

    #[test]
    fn note_text_must_be_text() {
        let mut w = World::new("nul");
        w.ok("notes", json!({"action": "create", "path": "Plain", "text": "hello\n"}));
        let version = w.version("Plain");
        assert!(w.call("notes", json!({"action": "write", "path": "Plain", "text": "a\0b", "version": version})).unwrap_err().contains("NUL"));
        assert!(w.call("notes", json!({"action": "append", "path": "Plain", "text": "\0"})).is_err());
        assert!(w.call("notes", json!({"action": "create", "path": "Bin", "text": "\0"})).is_err());
        assert_eq!(w.ok("notes", json!({"action": "read", "path": "Plain"})), format!("Plain.md (1 lines, version {})\nhello\n", version_of("hello\n")));
        assert!(w.call("notes", json!({"action": "read", "path": "Bin"})).is_err());
    }

    #[test]
    fn a_series_needs_a_real_date_to_lose_one_day_and_keeps_an_end_on_the_next_day() {
        let mut w = World::new("series-edges");
        // Fridays 09:00-10:00 from 2026-12-11.
        w.ok("calendar", json!({"action": "add", "title": "Shift", "start": "2026-12-11 09:00", "end": "10:00", "repeat": "every week"}));
        let id = w.events.events.iter().find(|e| e.title == "Shift").unwrap().id;
        for blank in ["", "  "] {
            assert!(w.call("calendar", json!({"action": "delete", "id": id, "date": blank})).unwrap_err().contains("date is empty"));
        }
        assert!(w.events.event(id).is_some(), "the series is still there");
        // An end on the next day: an overnight shift.
        w.ok("calendar", json!({"action": "update", "id": id, "end": "2026-12-12 10:00"}));
        assert_eq!(w.events.event(id).unwrap().duration(), Duration::hours(25));
        // An end on a later occurrence's day counts from that occurrence.
        w.ok("calendar", json!({"action": "update", "id": id, "end": "2026-12-18 10:30"}));
        let e = w.events.event(id).unwrap();
        assert_eq!((e.start, e.end), (at(2026, 12, 11, 9, 0), at(2026, 12, 11, 10, 30)));
    }

    #[test]
    fn writes_refuse_misplaced_fields_and_require_explicit_deletions() {
        let mut w = World::new("write-fields");
        w.ok("calendar", json!({"action":"add","title":"Class","start":"today","repeat":"every day"}));
        let id = w.events.events[0].id;
        let before = w.events.events.clone();
        for args in [
            json!({"action":"delete","id":id}),
            json!({"action":"delete","id":id,"from":"today"}),
            json!({"action":"delete","id":id,"series":true,"from":"today"}),
            json!({"action":"delete","id":id,"series":true,"date":"today"}),
            json!({"action":"delete","id":id,"series":true,"date":null}),
            json!({"action":"delete","id":id,"series":"true"}),
            json!({"action":"update","id":id,"date":null,"title":"Once"}),
        ] {
            assert!(w.call("calendar", args.clone()).is_err(), "{args}");
            assert_eq!(w.events.events, before);
        }
        w.ok("tasks", json!({"action":"add","title":"Keep"}));
        let id = w.task("Keep").id;
        assert!(w.call("tasks", json!({"action":"delete","id":id,"query":"Other"})).is_err());
        assert_eq!(w.task("Keep").id, id);
        w.ok("notes", json!({"action":"create","path":"Keep.md","text":"before"}));
        for args in [
            json!({"action":"edit","path":"Keep.md","find":"before"}),
            json!({"action":"edit","path":"Keep.md","find":"before","replace":null}),
            json!({"action":"write","path":"Keep.md","text":"after","find":"other"}),
        ] {
            assert!(w.call("notes", args).is_err());
        }
        assert_eq!(w.notes.open("Keep.md").unwrap().text, "before");
        w.ok("notes", json!({"action":"edit","path":"Keep.md","find":"before","replace":""}));
        assert_eq!(w.notes.open("Keep.md").unwrap().text, "");
    }

    #[test]
    fn note_edits_match_the_read_view_and_keep_line_endings() {
        let mut w = World::new("line-endings");
        for path in ["A.md", "B.txt", "C.py"] {
            let file = w.root.join("Notes database").join(path);
            std::fs::write(&file, "α\r\nβ\r\nγ").unwrap();
            let read = w.ok("notes", json!({"action":"read","path":path}));
            assert!(read.contains("α\nβ\nγ"));
            w.ok("notes", json!({"action":"edit","path":path,"find":"β\nγ","replace":"two\nthree"}));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "α\r\ntwo\r\nthree");
            w.ok("notes", json!({"action":"append","path":path,"text":"four\nfive\r\n"}));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "α\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
            let version = w.version(path);
            w.ok("notes", json!({"action":"write","path":path,"text":"one\ntwo\n","version":version}));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\r\ntwo\r\n");
        }
        w.ok("notes", json!({"action":"create","path":"Target.md"}));
        w.ok("notes", json!({"action":"link","path":"A.md","to":"Target.md"}));
        assert_eq!(w.notes.open("A.md").unwrap().text, "one\r\ntwo\r\n[[Target]]\r\n");
        assert_eq!(edit_text("a\nb\r\nc\nd\r\n", "b\nc", "x\r\ny").unwrap(), "a\nx\ny\nd\r\n");
        assert!(edit_text("a\nb\r\na\r\nb", "a\nb", "x").is_err());
    }

    #[test]
    fn long_lines_resume_at_a_unicode_column() {
        let mut w = World::new("columns");
        let line = "é".repeat(READ_CHARS);
        w.ok("notes", json!({"action":"create","path":"Long.md","text":format!("{line}尾\nnext")}));
        let first = w.ok("notes", json!({"action":"read","path":"Long.md"}));
        assert!(first.contains(&line) && first.ends_with("(more: offset=1, column=40001)\n"));
        let rest = w.ok("notes", json!({"action":"read","path":"Long.md","offset":1,"column":40001}));
        assert!(rest.ends_with("\n尾\nnext\n"), "{rest}");
        let end = w.ok("notes", json!({"action":"read","path":"Long.md","offset":3}));
        assert!(end.contains("end of note"));
    }

    #[test]
    fn agenda_pages_keep_their_dates_without_duplicates() {
        let mut w = World::new("agenda-pages");
        for i in 0..=MAX_ROWS {
            let mut t = Task::new(0, w.store.inbox_id(), format!("Task {i}"));
            t.due = Some(d(2026, 12, 9));
            t.status = Status::Doing;
            w.store.insert_task(t);
        }
        let first = w.ok("agenda", json!({"days":2}));
        let view = first.lines().next().unwrap().split_once("view=").unwrap().1;
        let next = json!({"days":2,"offset":MAX_ROWS,"view":view});
        let rest = w.ok("agenda", next.clone());
        assert!(first.contains("rows remaining 1. Continue with agenda days=2 offset=200"));
        assert_eq!(first.matches("- task ").count(), MAX_ROWS);
        assert_eq!(rest.matches("- task ").count(), 1);
        assert!(rest.contains("Wed 2026-12-09:\n- task ") && !rest.contains("Partial agenda"));
        let unique: std::collections::HashSet<_> = first.lines().chain(rest.lines()).filter(|l| l.starts_with("- task ")).collect();
        assert_eq!(unique.len(), MAX_ROWS + 1);
        assert!(w.call("agenda", json!({"days":2,"offset":MAX_ROWS})).is_err());
        assert!(w.call("agenda", json!({"days":1,"offset":MAX_ROWS,"view":view})).is_err());
        w.store.tasks[0].title.push('!');
        assert!(w.call("agenda", next.clone()).unwrap_err().contains("Restart"));
        w.store.tasks.remove(0);
        assert!(w.call("agenda", next).unwrap_err().contains("Restart"));
    }

    #[test]
    fn tasks_hide_linked_note_paths_when_notes_are_private() {
        let mut w = World::new("private-links");
        let mut t = Task::new(0, w.store.inbox_id(), "Sample".to_owned());
        t.note = Some("Personal/Plan.md".into());
        let id = w.store.insert_task(t);
        let get = json!({"action":"get","id":id});
        assert!(w.ok("tasks", get.clone()).contains("Personal/Plan.md"));
        w.settings.mcp.notes_read = false;
        assert!(!w.ok("tasks", get).contains("Personal/Plan.md"));
    }

    #[test]
    fn a_task_list_takes_only_filters_that_work() {
        let mut w = World::new("filters");
        for (title, due, priority, status) in [
            ("Late", "2026-12-07", "high", "todo"),
            ("Now", "2026-12-09 17:00", "low", "waiting"),
            ("Soon", "2026-12-11", "high", "doing"),
            ("Someday", "", "none", "todo"),
        ] {
            w.ok("tasks", json!({"action":"add","title":title,"due":due,"priority":priority,"status":status}));
        }
        for (filter, want) in [
            (json!({"priority":"high"}), vec!["Late", "Soon"]),
            (json!({"status":"waiting"}), vec!["Now"]),
            (json!({"due":"today"}), vec!["Now"]),
            (json!({"due":"2026-12-09..2026-12-11"}), vec!["Now", "Soon"]),
            (json!({"due":"overdue"}), vec!["Late"]),
            (json!({"due":"none"}), vec!["Someday"]),
            (json!({"due":"","title":null}), vec!["Late", "Now", "Soon", "Someday"]),
            (json!({"due":"overdue","priority":"low"}), vec![]),
        ] {
            let mut args = filter.clone();
            args["action"] = "list".into();
            let out = w.ok("tasks", args);
            for title in ["Late", "Now", "Soon", "Someday"] {
                assert_eq!(out.contains(&format!(" {title} ")), want.contains(&title), "{filter}: {out}");
            }
        }
        for (tool, args) in [
            ("tasks", json!({"action":"list","title":"Late"})),
            ("tasks", json!({"action":"list","remind":"30m"})),
            ("tasks", json!({"action":"lists","query":"Late"})),
            ("tasks", json!({"action":"list","due":"2026-12-11..2026-12-09"})),
            ("tasks", json!({"action":"list","due":"today 5pm"})),
            ("tasks", json!({"action":"list","show":"open","status":"done"})),
            ("calendar", json!({"action":"list","start":"2026-12-09"})),
            ("notes", json!({"action":"read","path":"A","query":"x"})),
        ] {
            assert!(w.call(tool, args.clone()).is_err(), "{args}");
        }
    }

    #[test]
    fn finished_tasks_are_found_in_the_archive() {
        let mut w = World::new("archive");
        for title in ["Essay on bridges", "Essay on tunnels"] {
            w.ok("tasks", json!({"action":"add","title":title,"status":"done","priority":"high"}));
        }
        let mut open = Task::new(900, w.store.inbox_id(), "Essay put away unfinished".to_owned());
        open.priority = Priority::High;
        let old = w.task("Essay on bridges").clone();
        let storage = Storage::new(w.root.clone());
        storage.append_archive(&[old.clone(), w.task("Essay on tunnels").clone(), open]).unwrap();
        w.store.tasks.retain(|t| t.id != old.id);
        for args in [json!({"action":"list","show":"done","query":"essay"}), json!({"action":"list","status":"done","priority":"high"}), json!({"action":"list","show":"all"})] {
            let out = w.ok("tasks", args);
            assert!(out.starts_with("2 tasks:\n"), "one is in both places, one isn't finished: {out}");
            assert!(out.lines().any(|l| l.starts_with("Essay on bridges") && l.ends_with("archived")), "{out}");
            assert!(out.lines().any(|l| l.starts_with('#') && l.contains("tunnels") && !l.ends_with("archived")), "{out}");
        }
        // A list archived with its tasks.
        let mut chemistry = w.store.lists[0].clone();
        (chemistry.id, chemistry.name) = (77, "Chemistry".into());
        let mut titration = old;
        (titration.id, titration.list, titration.title) = (901, 77, "Titration".into());
        let saved = json!({"list": chemistry, "folder": null, "tasks": [titration]});
        storage.append_records("Lists", &[saved.to_string().into_bytes()]).unwrap();
        for args in [json!({"action":"list","show":"done","list":"chemistry"}), json!({"action":"list","show":"done","query":"titration"})] {
            let out = w.ok("tasks", args);
            assert!(out.starts_with("1 tasks:\nTitration ") && out.contains("archived with the list Chemistry"), "{out}");
        }
        assert!(w.call("tasks", json!({"action":"list","show":"done","list":"Botany"})).unwrap_err().contains("Botany"));
        assert!(!w.ok("tasks", json!({"action":"list"})).contains("Essay"));
        assert!(!w.ok("tasks", json!({"action":"list","show":"done","priority":"low"})).contains("Essay"));
    }

    #[test]
    fn a_search_needs_every_word_and_puts_the_best_first() {
        let mut w = World::new("words");
        let far = format!("{} pendulum and its period", "filler ".repeat(40));
        for (path, text) in [
            ("Physics/Lab.md", "The pendulum\n\nMeasure the period"),
            ("Physics/Swing.md", far.as_str()),
            ("Physics/Pendulum period.md", "x"),
            ("Pendulum.md", "Its period is long"),
            ("Other.md", "pendulum only"),
        ] {
            w.ok("notes", json!({"action":"create","path":path,"text":text}));
        }
        let out = w.ok("notes", json!({"action":"search","query":"Period pendulum"}));
        let rows: Vec<&str> = out.lines().collect();
        assert_eq!(rows.len(), 4, "{out}");
        assert_eq!(rows[0], "Physics/Pendulum period.md (name)");
        assert!(rows[1].starts_with("Physics/Swing.md:1: \u{2026}") && rows[1].contains("pendulum and its period"), "{out}");
        assert!(out.contains("Pendulum.md:1: Its period is long"));
        let some = w.ok("notes", json!({"action":"search","query":"period pendulum","path":"Physics/","limit":2}));
        assert!(some.ends_with("(3 notes in all; more: offset=2)\n"), "{some}");
        assert_eq!(w.ok("notes", json!({"action":"search","query":"period pendulum","path":"physics","offset":2})), "Physics/Lab.md:1: The pendulum\n");
        assert_eq!(w.ok("notes", json!({"action":"search","query":"\"pendulum only\""})), "Other.md:1: pendulum only\n");
        assert!(w.ok("notes", json!({"action":"search","query":"\"period pendulum\""})).starts_with("No note"));
        assert!(w.call("notes", json!({"action":"search","query":" \"\" "})).is_err());
        assert_eq!(w.call("notes", json!({"action":"list","path":"Chemistry"})), Err("No folder Chemistry/".into()));
    }

    #[test]
    fn a_calendar_search_looks_at_every_date() {
        let mut w = World::new("find-events");
        for (title, start, repeat) in [
            ("Dentist", "2027-06-01 10:00", ""),
            ("Dentist long ago", "2020-01-02 09:00", ""),
            ("Dentist newsletter", "2025-01-06 08:00", "every week"),
            ("Dentist checkup", "2024-02-29 08:00", "every 2 years"),
            ("Lunch", "2026-12-10 12:00", ""),
        ] {
            w.ok("calendar", json!({"action":"add","title":title,"start":start,"repeat":repeat}));
        }
        let id = w.events.events.iter().find(|e| e.title == "Lunch").unwrap().id;
        w.events.event_mut(id).unwrap().title = "Dentist lunches".into();
        w.events.event_mut(id).unwrap().start = at(2026, 11, 2, 12, 0);
        w.events.event_mut(id).unwrap().end = at(2026, 11, 2, 13, 0);
        w.events.event_mut(id).unwrap().repeat = repeat_of("every week");
        w.events.event_mut(id).unwrap().repeat_until = Some(d(2026, 11, 20));
        let out = w.ok("calendar", json!({"action":"list","query":"DENTIST"}));
        let days: Vec<&str> = out.lines().filter_map(|l| l.split(' ').nth(3)).collect();
        assert_eq!(days, ["2026-12-14", "2027-06-01", "2028-02-28", "2026-11-16", "2020-01-02"], "{out}");
        assert!(out.starts_with("Next:\n") && out.contains("\nPast:\n"), "{out}");
        let later = w.ok("calendar", json!({"action":"list","query":"dentist","from":"2027-01-01"}));
        assert!(later.contains("2027-06-01") && !later.contains("Past") && !later.contains("2020"), "{later}");
        // Rare ones, one that is over today, and one that is still going on.
        for (title, start, repeat, until) in [
            ("Census", "2017-03-01", "every 12 years", None),
            ("Audit", "2016-03-01", "every 2 years", Some(d(2025, 12, 31))),
            ("Early shift", "2026-12-02 06:00", "every week", None),
            ("Early call", "2026-12-09 06:00", "", None),
        ] {
            w.ok("calendar", json!({"action":"add","title":title,"start":start,"repeat":repeat}));
            w.events.events.last_mut().unwrap().repeat_until = until;
        }
        for (query, want) in [
            ("census", "Next:\n- #8 Thu 2029-03-01"),
            ("audit", "Past:\n- #9 Fri 2024-03-01"),
            ("shift", "Next:\n- #10 Wed 2026-12-16"),
            ("early call", "Past:\n- #11 Wed 2026-12-09"),
        ] {
            let out = w.ok("calendar", json!({"action":"list","query":query}));
            assert!(out.starts_with(want), "{query}: {out}");
        }
        assert!(w.ok("calendar", json!({"action":"list","query":"dentist","days":3})).starts_with("No events"));
        assert_eq!(w.ok("calendar", json!({"action":"list","query":"zebra"})), "No events match zebra\n");
        assert!(w.call("calendar", json!({"action":"list","calendar":"Nope"})).unwrap_err().contains("Calendars:"));
    }

    fn repeat_of(text: &str) -> Option<model::Recurrence> {
        crate::quickadd::parse_exact(&format!("x {text}"), at(2026, 12, 9, 8, 0), true).recurrence
    }

    #[test]
    fn replacing_a_note_never_drops_text_the_assistant_has_not_seen() {
        let mut w = World::new("stale");
        w.ok("notes", json!({"action":"create","path":"Plan.md","text":"one\ntwo\n"}));
        let seen = w.version("Plan");
        assert!(!w.ok("notes", json!({"action":"read","path":"Plan","limit":1})).contains("version"), "the rest is unseen");
        assert!(w.ok("notes", json!({"action":"read","path":"Plan","offset":2})).contains(&seen));
        assert!(w.call("notes", json!({"action":"write","path":"Plan","text":"new"})).unwrap_err().contains("read it to its end"));
        let file = w.root.join("Notes database/Plan.md");
        std::fs::write(&file, "one\ntwo\ntyped\n").unwrap();
        assert!(w.call("notes", json!({"action":"write","path":"Plan","text":"new","version":seen})).unwrap_err().contains("Read it again"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\ntwo\ntyped\n");
        let now = w.version("Plan");
        let wrote = w.ok("notes", json!({"action":"write","path":"Plan","text":"new","version":now}));
        // What it wrote, it has seen.
        let next = wrote.trim().rsplit(' ').next().unwrap().to_owned();
        w.ok("notes", json!({"action":"write","path":"Plan","text":"newer","version":next}));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "newer");
        // Line endings don't show in a read, so they don't count.
        assert_eq!(version_of("a\r\nb"), version_of("a\nb"));
    }

    #[test]
    fn a_read_brings_the_pictures_on_the_lines_it_shows() {
        let mut w = World::new("pictures");
        w.settings.mcp.picture_folders.clear();
        w.settings.mcp.pictures_from = PictureSource::Folders;
        let far = std::env::temp_dir().join("elsewhere.png");
        let text = format!("![a](Lab.assets/a.png) ![b](../b%20c.png)\n`![no](no.png)`\n![far](<{}>)\n![a](Lab.assets/a.png)\n", far.display());
        w.ok("notes", json!({"action":"create","path":"Physics/Lab","text":text}));
        let seen = |w: &mut World, more: Value| {
            let mut args = json!({"action":"read","path":"Lab"});
            args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let out = w.ok("notes", args);
            let found: Vec<_> = w.pictures.items.iter().map(|p| (p.rel.clone(), p.line.unwrap())).collect();
            (out, found, w.pictures.side)
        };
        let (out, found, side) = seen(&mut w, json!({}));
        assert_eq!(found, [("Physics/Lab.assets/a.png".to_owned(), 1), ("b c.png".to_owned(), 1)]);
        assert!(out.ends_with("(Not shown, kept outside the notes folder: pictures on line 3)\n"), "{out}");
        assert_eq!(side, 1024);
        assert_eq!(seen(&mut w, json!({"offset":4})).1, [("Physics/Lab.assets/a.png".to_owned(), 4)]);
        assert_eq!(seen(&mut w, json!({"offset":1,"limit":1,"column":10})).1, [("b c.png".to_owned(), 1)]);
        assert_eq!(seen(&mut w, json!({"limit":1,"pictures":false})).1, []);
        w.settings.mcp.notes_pictures = false;
        let (out, found, _) = seen(&mut w, json!({}));
        assert!(found.is_empty() && out.ends_with("(The user has turned off pictures for assistants)\n"), "{out}");
        assert!(w.call("notes", json!({"action":"read","path":"b c.png"})).unwrap_err().starts_with("Not allowed"));
        w.settings.mcp.notes_pictures = true;
        assert_eq!(w.ok("notes", json!({"action":"read","path":"/b c.png"})), "b c.png");
        assert_eq!(w.pictures, Pictures { side: FULL_SIDE, items: vec![Picture { rel: "b c.png".into(), line: None }], from: PictureSource::Folders, folders: w.settings.mcp.picture_folders.clone(), ..Pictures::default() });
        assert!(w.call("notes", json!({"action":"read","path":"Lab","pictures":"no"})).is_err());
    }

    #[test]
    fn a_picture_is_added_from_a_picked_folder_only() {
        let mut w = World::new("add-picture");
        let picked = w.root.join("Picked");
        std::fs::create_dir_all(picked.join(".hidden")).unwrap();
        let png = images::test_png(3);
        for file in ["Picked/board.png", "Picked/.hidden/board.png", "private.png"] {
            std::fs::write(w.root.join(file), &png).unwrap();
        }
        std::fs::write(picked.join("fake.png"), "no picture").unwrap();
        w.settings.mcp.picture_folders = vec![picked.to_str().unwrap().to_owned()];
        w.settings.mcp.pictures_from = PictureSource::Folders;
        // What is elsewhere stays unknown, whether it exists or not.
        for name in ["private.png", "none.png"] {
            let refused = w.call("notes", json!({"action":"create","path":format!("{name}.md"),"text":"x"})).and_then(|_| w.call("notes", json!({"action":"add_picture","path":name,"file":w_path(&w.root, name)})));
            assert!(refused.unwrap_err().contains("isn't in a folder"));
        }
        // Assistants always leave a copy with the note.
        w.settings.image_storage = ImageStorage::LinkOriginal;
        w.ok("notes", json!({"action":"create","path":"Lab.md","text":"# Lab\r\nSetup:\r\nResults\r\n```\r\ncode\r\n```\r\n"}));
        let file = |name: &str| w_path(&picked, name);
        let add = |file: String, more: Value| {
            let mut args = json!({"action":"add_picture","path":"Lab","file":file});
            args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            args
        };
        let outside = w_path(&w.root, "private.png");
        let sneaky = w_path(&picked, "../private.png");
        for (file, more) in [
            (outside, json!({})),
            (sneaky, json!({})),
            (file(".hidden/board.png"), json!({})),
            (file("fake.png"), json!({})),
            (file("none.png"), json!({})),
            ("board.png".into(), json!({})),
            (file("board.png"), json!({"find":"no such text"})),
            (file("board.png"), json!({"find":"code"})),
        ] {
            let args = add(file, more);
            assert!(w.call("notes", args.clone()).is_err(), "{args}");
        }
        assert!(!w.root.join("Notes database/Lab.assets").exists(), "a refused picture leaves nothing behind");
        let out = w.ok("notes", add(file("board.png"), json!({"find":"Setup:","text":"The [board]\n| after class"})));
        assert_eq!(out, "Added a picture to Lab.md\n![The board after class](Lab.assets/board.png)");
        w.ok("notes", add(file("board.png"), json!({})));
        let text = std::fs::read_to_string(w.root.join("Notes database/Lab.md")).unwrap();
        assert_eq!(text, "# Lab\r\nSetup:\r\n\r\n![The board after class](Lab.assets/board.png)\r\n\r\nResults\r\n```\r\ncode\r\n```\r\n\r\n![board](Lab.assets/board.png)\r\n");
        assert_eq!(std::fs::read(w.root.join("Notes database/Lab.assets/board.png")).unwrap(), png);
        w.settings.mcp.picture_folders.clear();
        assert!(w.call("notes", add(file("board.png"), json!({}))).unwrap_err().contains("pick a folder"));
        // Anywhere: what isn't a picture is still refused, and so is the trash.
        w.settings.mcp.pictures_from = PictureSource::Computer;
        std::fs::create_dir_all(w.root.join("Notes database/.trash")).unwrap();
        std::fs::write(w.root.join("Notes database/.trash/old.png"), &png).unwrap();
        assert!(w.ok("notes", add(file(".hidden/board.png"), json!({}))).starts_with("Added a picture to Lab.md"));
        for refused in [file("fake.png"), w_path(&w.root, "Notes database/.trash/old.png"), "board.png".into()] {
            assert!(w.call("notes", add(refused.clone(), json!({}))).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_picture_leaves_the_rest_of_the_note_as_it_is() {
        let put = |text: &str, find: &str| with_picture(text, Some(find), "![x](x.png)").unwrap();
        // Mixed line endings.
        assert_eq!(put("# Lab\r\none\ntwo\nthree\n", "one"), "# Lab\r\none\r\n\r\n![x](x.png)\r\n\ntwo\nthree\n");
        assert_eq!(put("one\ntwo\r\n\r\nthree", "o\r\ntwo".trim_start_matches("o\r\n")), "one\ntwo\n\n![x](x.png)\r\n\r\nthree");
        assert_eq!(with_picture("", None, "![x](x.png)").unwrap(), "![x](x.png)\n");
        // After what a paragraph would break.
        let table = "| Day | H |\n| --- | --- |\n| Mon | 3 |\n| Tue | 5 |";
        assert_eq!(put(&format!("{table}\nafter\n"), "Mon"), format!("{table}\n\n![x](x.png)\n\nafter\n"));
        assert_eq!(put("$$\na\nb\n$$\nafter", "a\nb"), "$$\na\nb\n$$\n\n![x](x.png)\n\nafter");
        assert_eq!(put("---\ntags: x\nid: 1\n---\n\nText", "tags"), "---\ntags: x\nid: 1\n---\n\n![x](x.png)\n\nText");
        assert_eq!(put("---\n\nText\n\n---\n\nEnd here", "End"), "---\n\nText\n\n---\n\nEnd here\n\n![x](x.png)\n");
    }

    fn w_path(folder: &Path, name: &str) -> String {
        folder.join(name).to_str().unwrap().to_owned()
    }

    #[test]
    fn the_tool_list_stays_small() {
        // Every client sends this with each conversation: keep it lean.
        let size = |s| serde_json::to_string(&list(s)).unwrap().len();
        let (all, usual) = (size(&access::everything()), size(&access::recommended()));
        assert!(all < 4_000 && usual < 3_800, "tool list is {all} bytes, and {usual} as recommended");
        let all = list(&access::everything());
        let names: Vec<_> = all.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["agenda", "tasks", "notes", "calendar"]);
        // Every field a tool takes is in its schema, and the other way round.
        for (tool, fields) in [("tasks", TASK_FIELDS), ("notes", NOTE_FIELDS), ("calendar", EVENT_FIELDS)] {
            let schema = &all.as_array().unwrap().iter().find(|t| t["name"] == tool).unwrap()["inputSchema"]["properties"];
            // In the schema of one tool only.
            let elsewhere = |f: &str| (f == "version" && tool != "notes") || (matches!(f, "limit" | "offset") && tool == "calendar");
            let unlisted = |f: &str| UNLISTED.contains(&f) || elsewhere(f);
            let mut keys: Vec<String> = schema.as_object().unwrap().keys().cloned().collect();
            let mut want: Vec<String> = fields.iter().filter(|s| **s != MADE && !unlisted(s)).map(|s| s.to_string()).collect();
            keys.sort();
            want.sort();
            assert_eq!(keys, want, "{tool}");
            for field in fields.iter().filter(|f| unlisted(f)) {
                assert!(super::super::help::of(tool).contains(field), "{tool} help says nothing of {field}");
            }
        }
    }

    #[test]
    fn the_tool_list_has_only_what_is_allowed() {
        let mut s = access::recommended();
        let tool = |s: &model::McpSettings, name: &str| list(s).as_array().unwrap().iter().find(|t| t["name"] == name).cloned();
        let calendar = tool(&s, "calendar").unwrap();
        assert_eq!(calendar["inputSchema"]["properties"]["action"]["enum"], json!(["list", "free", "add", "organize", "history", "restore", "help"]));
        assert!(calendar["description"].as_str().unwrap().ends_with("Turned off by the user: update, delete, archive."), "{calendar}");
        assert!(calendar["inputSchema"]["properties"].get("series").is_none() && calendar["inputSchema"]["properties"].get("start").is_some());
        assert_eq!(calendar["annotations"], json!({"openWorldHint": false, "destructiveHint": false}));
        s.calendar_add = false;
        assert_eq!(tool(&s, "calendar").unwrap()["annotations"]["readOnlyHint"], true);
        s.calendar_read = false;
        assert!(tool(&s, "calendar").is_none() && tool(&s, "agenda").is_some());
        s.tasks_read = false;
        assert!(tool(&s, "tasks").is_none() && tool(&s, "agenda").is_none(), "adding needs seeing");
        s.enabled = false;
        assert_eq!(list(&s), json!([]));
    }

    #[test]
    fn urgent_and_snooze_are_set_and_go_back() {
        let mut w = World::new("urgent");
        w.ok("tasks", json!({"action": "add", "title": "Essay", "due": "2026-12-10 17:00", "urgent": false, "remind": "2h"}));
        let id = w.task("Essay").id;
        assert_eq!(w.task("Essay").urgent, Some(false));
        assert!(w.ok("tasks", json!({"action": "get", "id": id})).contains("not urgent"));
        assert!(w.ok("tasks", json!({"action": "list", "urgent": true})).starts_with("No tasks"));
        w.ok("tasks", json!({"action": "update", "id": id, "urgent": "auto"}));
        assert_eq!(w.task("Essay").urgent, None);
        assert!(w.ok("tasks", json!({"action": "get", "id": id})).contains("urgent: yes (automatic"));
        assert!(w.ok("tasks", json!({"action": "list", "urgent": true, "important": false})).contains("Essay"));
        assert!(w.err("tasks", json!({"action": "update", "id": id, "urgent": "very"})).contains("true, false or"));

        let mut to = |text: &str| {
            w.ok("tasks", json!({"action": "update", "id": id, "snooze": text}));
            w.task("Essay").snoozed_until.map(|at| at.format("%d %H:%M").to_string())
        };
        assert_eq!(to("30m").as_deref(), Some("09 08:30"));
        assert_eq!(to("2 hours").as_deref(), Some("09 10:00"));
        assert_eq!(to("1d").as_deref(), Some("10 08:00"));
        assert_eq!(to("tomorrow").as_deref(), Some("10 09:00"));
        assert_eq!(to("2026-12-11 07:15").as_deref(), Some("11 07:15"));
        assert_eq!(to("at 4pm").as_deref(), Some("09 16:00"));
        assert_eq!(to(""), None);
        for bad in ["2026-12-01", "later", "9999999999999999999d", "0m"] {
            assert!(w.err("tasks", json!({"action": "update", "id": id, "snooze": bad})).contains("snooze"), "{bad}");
        }
        w.ok("tasks", json!({"action": "update", "id": id, "snooze": "1h"}));
        assert!(w.ok("tasks", json!({"action": "get", "id": id})).contains("snoozed until: Wed 2026-12-09 09:00"));
        // A reminder that has been stays quiet once its snooze is taken back.
        if let Some(t) = w.store.task_mut(id) {
            t.reminder = Some(d(2026, 12, 9).and_hms_opt(7, 0, 0).unwrap());
        }
        w.ok("tasks", json!({"action": "update", "id": id, "snooze": ""}));
        assert!(w.task("Essay").reminder_fired);
        // Another due date or finishing ends one, unless the call sets its own.
        w.ok("tasks", json!({"action": "update", "id": id, "due": "2026-12-20", "snooze": "1h"}));
        assert!(w.task("Essay").snoozed_until.is_some());
        w.ok("tasks", json!({"action": "update", "id": id, "due": "2026-12-21"}));
        assert!(w.task("Essay").snoozed_until.is_none());
        assert!(w.err("tasks", json!({"action": "update", "id": id, "status": "done", "snooze": "1h"})).contains("nothing to snooze"));
        assert!(w.err("tasks", json!({"action": "add", "title": "New", "snooze": "1h"})).contains("doesn't apply"));
    }

    #[test]
    fn a_snooze_outlasts_the_automatic_reminder_worked_out_later() {
        let w = tests_support::World::new("snooze");
        let mut st = w.window();
        let run = super::super::bridge::run_in_app;
        run(&mut st, "tasks", &json!({"action": "add", "title": "Essay", "due": "2099-01-02 10:00"})).unwrap();
        let id = st.store.tasks[0].id;
        st.reminder_alerts.push(id);
        run(&mut st, "tasks", &json!({"action": "update", "id": id, "snooze": "2h"})).unwrap();
        let until = st.store.tasks[0].snoozed_until;
        assert!(until.is_some() && st.reminder_alerts.is_empty());
        crate::reminders::tick(&mut st);
        assert_eq!(st.store.tasks[0].snoozed_until, until);
    }

    #[test]
    fn tasks_are_listed_in_the_order_asked_for() {
        let mut w = World::new("sorted");
        for (title, due) in [("B", "2026-12-12"), ("A", "2026-12-11"), ("C", "2026-12-10")] {
            w.ok("tasks", json!({"action": "add", "title": title, "due": due, "list": "Inbox"}));
        }
        let mut titles = |sort: &str| -> String {
            let listed = w.ok("tasks", json!({"action": "list", "list": "Inbox", "sort": sort}));
            listed.lines().skip(1).map(|l| l.split(' ').nth(1).unwrap().to_owned()).collect()
        };
        assert_eq!([titles(""), titles("due"), titles("manual"), titles("title")], ["CAB", "CAB", "BAC", "ABC"]);
        assert!(w.err("tasks", json!({"action": "list", "sort": "color"})).contains("manual, due"));
    }
}

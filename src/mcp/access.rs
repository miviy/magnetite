//! What an assistant may do: Settings > MCP, checked on every call.
//!
//! Every call goes through `tools::call`, which asks [`check`] before it
//! touches anything, both in the window and in the server working on the
//! files. An action this module doesn't name is refused, so a new action
//! can't be used until it has a permission here.
//!
//! The permissions come from the window's memory or from `settings.json`.
//! No tool can change them: tools only see `&Settings`, and notes can only
//! be written under `notes/`. So an assistant can't widen its own access
//! through Magnetite's tools.

use serde_json::Value;

use crate::model::{McpSettings, PictureSource};

/// What a refusal tells the assistant when assistant access is off.
pub const OFF: &str = "Assistant access is turned off in Magnetite (Settings > AI assistants). Nothing was read or changed.";

/// The actions of each tool, as their schemas list them.
pub const TASK_ACTIONS: &[&str] = &["list", "get", "add", "update", "delete", "lists", "organize", "archive", "focus", "history", "restore", "help"];
pub const NOTE_ACTIONS: &[&str] = &["list", "search", "read", "outline", "links", "create", "write", "append", "edit", "link", "find_pictures", "add_picture", "draw", "move", "organize", "delete", "history", "restore", "help"];
pub const EVENT_ACTIONS: &[&str] = &["list", "free", "add", "update", "delete", "organize", "archive", "history", "restore", "help"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    Tasks,
    Calendar,
    Notes,
}

impl Area {
    pub const ALL: [Area; 3] = [Area::Tasks, Area::Calendar, Area::Notes];

    pub fn label(self) -> &'static str {
        match self {
            Area::Tasks => "Tasks",
            Area::Calendar => "Calendar",
            Area::Notes => "Notes",
        }
    }
}

/// One thing an assistant can be allowed to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Perm {
    TasksRead,
    TasksAdd,
    TasksChange,
    TasksArchive,
    TasksFocus,
    TasksDelete,
    CalendarRead,
    CalendarAdd,
    CalendarChange,
    CalendarArchive,
    CalendarDelete,
    NotesRead,
    NotesPictures,
    NotesAdd,
    NotesChange,
    NotesMove,
    NotesDelete,
}

impl Perm {
    pub const ALL: [Perm; 17] = [
        Perm::TasksRead,
        Perm::TasksAdd,
        Perm::TasksChange,
        Perm::TasksArchive,
        Perm::TasksFocus,
        Perm::TasksDelete,
        Perm::CalendarRead,
        Perm::CalendarAdd,
        Perm::CalendarChange,
        Perm::CalendarArchive,
        Perm::CalendarDelete,
        Perm::NotesRead,
        Perm::NotesPictures,
        Perm::NotesAdd,
        Perm::NotesChange,
        Perm::NotesMove,
        Perm::NotesDelete,
    ];

    pub fn area(self) -> Area {
        use Perm::*;
        match self {
            TasksRead | TasksAdd | TasksChange | TasksArchive | TasksFocus | TasksDelete => Area::Tasks,
            CalendarRead | CalendarAdd | CalendarChange | CalendarArchive | CalendarDelete => Area::Calendar,
            NotesRead | NotesPictures | NotesAdd | NotesChange | NotesMove | NotesDelete => Area::Notes,
        }
    }

    /// The row's label in Settings > MCP, under its area's heading.
    pub fn label(self) -> &'static str {
        use Perm::*;
        match self {
            TasksRead => "See tasks and lists",
            TasksAdd => "Add tasks",
            TasksChange => "Change tasks",
            TasksArchive => "Archive tasks and lists",
            TasksFocus => "Use the focus timer",
            TasksDelete => "Delete tasks",
            CalendarRead => "See events",
            CalendarAdd => "Add events",
            CalendarChange => "Change events",
            CalendarArchive => "Archive events and calendars",
            CalendarDelete => "Delete events",
            NotesRead => "Read and search notes",
            NotesPictures => "See pictures in notes",
            NotesAdd => "Create and append",
            NotesChange => "Replace and edit text",
            NotesMove => "Rename and move",
            NotesDelete => "Delete notes",
        }
    }

    pub fn help(self) -> &'static str {
        use Perm::*;
        match self {
            TasksRead => "List and search tasks and lists, and see them in the agenda, their earlier versions and what is in the trash and the archive.",
            TasksAdd => "Add new tasks, lists and folders, and bring them back from the trash.",
            TasksChange => "Edit, complete, reschedule, snooze and move tasks, and rename, color and reorder lists, folders and tags. Earlier versions are kept in the task history.",
            TasksArchive => "Move tasks and whole lists to the archive. Settings > Archive has them, and an assistant that may also add tasks can bring them back.",
            TasksFocus => "Start, pause and stop the focus timer, and log focus sessions. The timer runs only while Magnetite is open and Settings > Focus timer has it on.",
            TasksDelete => "Move tasks and lists to the trash, and remove folders and tags. You can restore tasks and lists from the Trash.",
            CalendarRead => "List and search events, and see them in the agenda, their earlier versions and what is in the trash and the archive.",
            CalendarAdd => "Add new events and calendars, and bring them back from the trash.",
            CalendarChange => "Edit and move events, and rename, color, reorder and hide calendars. Earlier versions are kept in the event history.",
            CalendarArchive => "Move events and whole calendars to the archive. Settings > Archive has them, and an assistant that may also add events can bring them back.",
            CalendarDelete => "Move events and calendars to the trash, where you can restore them, or delete one day of a repeating event.",
            NotesRead => "List, search and read notes and their earlier versions, and see what links to them and what is in the trash.",
            NotesPictures => "Send the pictures in a note along when an assistant reads it, and let it look at others from where you choose below.",
            NotesAdd => "Create notes and folders, bring them back from the trash, add text at the end of a note, draw diagrams, and add pictures. Changing a drawing also takes the permissions to see pictures and to change notes.",
            NotesChange => "Replace a note's text, edit part of it, add a link to another note, or pin and star notes. Replaced text stays in the note's history.",
            NotesMove => "Rename and move notes and folders. Links to them in other notes are updated, as when you move them.",
            NotesDelete => "Move notes and folders to the trash. You can restore them from the Trash.",
        }
    }

    /// What it allows, for a refusal: "deleting tasks".
    fn doing(self) -> &'static str {
        use Perm::*;
        match self {
            TasksRead => "seeing tasks",
            TasksAdd => "adding tasks",
            TasksChange => "changing tasks",
            TasksArchive => "archiving tasks",
            TasksFocus => "using the focus timer",
            TasksDelete => "deleting tasks",
            CalendarRead => "seeing the calendar",
            CalendarAdd => "adding events",
            CalendarChange => "changing events",
            CalendarArchive => "archiving events",
            CalendarDelete => "deleting events",
            NotesRead => "reading notes",
            NotesPictures => "seeing pictures",
            NotesAdd => "adding notes",
            NotesChange => "changing note text",
            NotesMove => "renaming and moving notes",
            NotesDelete => "deleting notes",
        }
    }

    pub fn slot(self, s: &mut McpSettings) -> &mut bool {
        use Perm::*;
        match self {
            TasksRead => &mut s.tasks_read,
            TasksAdd => &mut s.tasks_add,
            TasksChange => &mut s.tasks_change,
            TasksArchive => &mut s.tasks_archive,
            TasksFocus => &mut s.tasks_focus,
            TasksDelete => &mut s.tasks_delete,
            CalendarRead => &mut s.calendar_read,
            CalendarAdd => &mut s.calendar_add,
            CalendarChange => &mut s.calendar_change,
            CalendarArchive => &mut s.calendar_archive,
            CalendarDelete => &mut s.calendar_delete,
            NotesRead => &mut s.notes_read,
            NotesPictures => &mut s.notes_pictures,
            NotesAdd => &mut s.notes_add,
            NotesChange => &mut s.notes_change,
            NotesMove => &mut s.notes_move,
            NotesDelete => &mut s.notes_delete,
        }
    }

    /// The area's "see" permission, which every other one in it needs: an
    /// answer, or an error, about a change shows what is there.
    pub fn read(self) -> Perm {
        match self.area() {
            Area::Tasks => Perm::TasksRead,
            Area::Calendar => Perm::CalendarRead,
            Area::Notes => Perm::NotesRead,
        }
    }

    pub fn allowed(self, s: &McpSettings) -> bool {
        use Perm::*;
        match self {
            TasksRead => s.tasks_read,
            TasksAdd => s.tasks_add,
            TasksChange => s.tasks_change,
            TasksArchive => s.tasks_archive,
            TasksFocus => s.tasks_focus,
            TasksDelete => s.tasks_delete,
            CalendarRead => s.calendar_read,
            CalendarAdd => s.calendar_add,
            CalendarChange => s.calendar_change,
            CalendarArchive => s.calendar_archive,
            CalendarDelete => s.calendar_delete,
            NotesRead => s.notes_read,
            NotesPictures => s.notes_pictures,
            NotesAdd => s.notes_add,
            NotesChange => s.notes_change,
            NotesMove => s.notes_move,
            NotesDelete => s.notes_delete,
        }
    }
}

/// The permission an action needs, or `None` for one Magnetite doesn't
/// know (which is refused). `organize` and `restore` need more for what is
/// there already (`organize.rs`, `manage.rs`, `history.rs`, `archive.rs`).
pub fn needs(tool: &str, action: &str) -> Option<Perm> {
    use Perm::*;
    Some(match (tool, action) {
        ("tasks", "list" | "get" | "lists" | "history" | "help") => TasksRead,
        ("tasks", "add" | "organize" | "restore") => TasksAdd,
        ("tasks", "update") => TasksChange,
        ("tasks", "archive") => TasksArchive,
        ("tasks", "focus") => TasksFocus,
        ("tasks", "delete") => TasksDelete,
        ("calendar", "list" | "free" | "history" | "help") => CalendarRead,
        ("calendar", "add" | "organize" | "restore") => CalendarAdd,
        ("calendar", "update") => CalendarChange,
        ("calendar", "archive") => CalendarArchive,
        ("calendar", "delete") => CalendarDelete,
        ("notes", "list" | "search" | "read" | "outline" | "links" | "history" | "help") => NotesRead,
        ("notes", "find_pictures") => NotesPictures,
        ("notes", "create" | "append" | "add_picture" | "draw" | "organize" | "restore") => NotesAdd,
        ("notes", "write" | "edit" | "link") => NotesChange,
        ("notes", "move") => NotesMove,
        ("notes", "delete") => NotesDelete,
        _ => return None,
    })
}

/// Whether the action changes something, for the list of what was done.
pub fn changes(tool: &str, action: &str) -> bool {
    needs(tool, action).is_some_and(|p| p != p.read() && p != Perm::NotesPictures)
}

/// Why a call may not run.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Assistant access is off.
    Off,
    /// The user turned this off; says what, as in [`Perm::doing`].
    Denied(&'static str),
    /// Pictures can be added only from folders the user picked: none so far.
    NoFolders,
    /// A tool or action Magnetite doesn't know, or a call without one.
    Invalid(String),
}

impl Refused {
    pub fn message(&self) -> String {
        match self {
            Refused::Off => OFF.to_owned(),
            Refused::Denied(doing) => {
                format!("Not allowed: the user has turned off {doing} for assistants in Magnetite (Settings > AI assistants). Nothing was changed.")
            }
            Refused::NoFolders => {
                "Not allowed yet: the user has to pick a folder that pictures may come from (Settings > AI assistants > Picture folders). Nothing was changed.".to_owned()
            }
            Refused::Invalid(why) => why.clone(),
        }
    }
}

/// Whether `tool` may run with `args`. Anything not named here is refused.
pub fn check(s: &McpSettings, tool: &str, args: &Value) -> Result<(), Refused> {
    if !s.enabled {
        return Err(Refused::Off);
    }
    let actions = match tool {
        // The agenda shows what the user lets the assistant see (tools::agenda).
        "agenda" if s.tasks_read || s.calendar_read => return Ok(()),
        "agenda" => return Err(Refused::Denied("seeing tasks and the calendar")),
        "tasks" => TASK_ACTIONS,
        "notes" => NOTE_ACTIONS,
        "calendar" => EVENT_ACTIONS,
        _ => return Err(Refused::Invalid(format!("Unknown tool {tool}"))),
    };
    let action = match args.get("action") {
        None | Some(Value::Null) => return Err(Refused::Invalid("action is required".into())),
        Some(Value::String(a)) => a.as_str(),
        Some(_) => return Err(Refused::Invalid("action must be a string".into())),
    };
    match needs(tool, action) {
        // Changing what it can't see would still show it: "Updated #4 Rent
        // due Fri", a "No task #5", whether a find matched.
        Some(p) if !p.read().allowed(s) => Err(Refused::Denied(p.read().doing())),
        Some(p) if !p.allowed(s) => Err(Refused::Denied(p.doing())),
        // A drawing to change is seen, and what it was goes.
        Some(_) if action == "draw" && given(args, "file") && !s.notes_pictures => Err(Refused::Denied(Perm::NotesPictures.doing())),
        Some(_) if action == "draw" && given(args, "file") && given(args, "text") && !s.notes_change => Err(Refused::Denied(Perm::NotesChange.doing())),
        // So is a picture it would put into a note.
        Some(_) if action == "add_picture" && !s.notes_pictures => Err(Refused::Denied(Perm::NotesPictures.doing())),
        Some(_) if matches!(action, "find_pictures" | "add_picture") && s.pictures_from == PictureSource::Folders && s.picture_folders.is_empty() => Err(Refused::NoFolders),
        Some(_) => Ok(()),
        None => Err(Refused::Invalid(format!("Unknown action \u{201c}{action}\u{201d}. Actions: {}", actions.join(", ")))),
    }
}

fn given(args: &Value, field: &str) -> bool {
    args.get(field).is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
}

/// Whether the user allows `perm`, for what a call turns out to do.
pub fn require(s: &McpSettings, perm: Perm) -> Result<(), Refused> {
    if !s.enabled {
        return Err(Refused::Off);
    }
    if perm.allowed(s) { Ok(()) } else { Err(Refused::Denied(perm.doing())) }
}

/// What the user turned off, when the error `text` says that.
pub(super) fn denied(text: &str) -> Option<&'static str> {
    Perm::ALL.into_iter().map(Perm::doing).find(|doing| text.contains(&Refused::Denied(doing).message()))
}

/// Assistants allowed in, with every permission on, for tests of what the
/// tools do.
#[cfg(test)]
pub fn everything() -> McpSettings {
    let mut s = recommended();
    for p in Perm::ALL {
        *p.slot(&mut s) = true;
    }
    s.picture_folders.push(std::env::temp_dir().join("magnetite-mcp-picked").to_string_lossy().into_owned());
    s
}

/// Assistants allowed in, with the recommended permissions.
#[cfg(test)]
pub fn recommended() -> McpSettings {
    McpSettings { enabled: true, ..McpSettings::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_listed_action_has_a_permission_and_nothing_else_does() {
        for (tool, actions) in [("tasks", TASK_ACTIONS), ("notes", NOTE_ACTIONS), ("calendar", EVENT_ACTIONS)] {
            for action in actions {
                assert!(needs(tool, action).is_some(), "{tool} {action} has no permission");
            }
            for odd in ["", "LIST", "remove", "rename", "trash", "settings"] {
                assert_eq!(needs(tool, odd), None, "{tool} {odd}");
            }
        }
        assert_eq!(needs("shell", "list"), None);
        // Each permission is reachable from some action, and its slot is its own.
        for p in Perm::ALL {
            let mut s = McpSettings { enabled: true, ..everything() };
            *p.slot(&mut s) = false;
            assert!(!p.allowed(&s));
            assert_eq!(Perm::ALL.iter().filter(|q| !q.allowed(&s)).count(), 1, "{p:?} shares a field");
        }
    }

    #[test]
    fn the_recommended_defaults_read_and_add_but_never_delete() {
        // Off until the user lets assistants in.
        let off = McpSettings::default();
        assert!(!off.enabled);
        assert_eq!(check(&off, "agenda", &json!({})), Err(Refused::Off));
        let s = recommended();
        for p in Perm::ALL {
            let label = p.label();
            match p {
                Perm::TasksDelete | Perm::CalendarDelete | Perm::CalendarChange | Perm::CalendarArchive | Perm::NotesMove | Perm::NotesDelete => {
                    assert!(!p.allowed(&s), "{label}")
                }
                _ => assert!(p.allowed(&s), "{label}"),
            }
        }
        let call = |tool: &str, action: &str| check(&s, tool, &json!({"action": action}));
        assert_eq!(call("tasks", "delete"), Err(Refused::Denied("deleting tasks")));
        assert_eq!(call("calendar", "update"), Err(Refused::Denied("changing events")));
        assert_eq!(call("notes", "move"), Err(Refused::Denied("renaming and moving notes")));
        assert_eq!(call("notes", "delete"), Err(Refused::Denied("deleting notes")));
        assert_eq!(call("tasks", "update"), Ok(()));
        assert_eq!(call("notes", "append"), Ok(()));
        assert_eq!(call("notes", "link"), Ok(()));
        assert_eq!(call("notes", "links"), Ok(()));
    }

    #[test]
    fn unknown_or_missing_actions_and_tools_are_refused() {
        let s = everything();
        assert!(matches!(check(&s, "tasks", &json!({"action": "purge"})), Err(Refused::Invalid(m)) if m.contains("Actions: list, get")));
        assert_eq!(check(&s, "tasks", &json!({})), Err(Refused::Invalid("action is required".into())));
        assert_eq!(check(&s, "tasks", &Value::Null), Err(Refused::Invalid("action is required".into())));
        assert_eq!(check(&s, "notes", &json!({"action": 3})), Err(Refused::Invalid("action must be a string".into())));
        assert!(matches!(check(&s, "settings", &json!({"action": "update"})), Err(Refused::Invalid(_))));
        assert_eq!(check(&s, "agenda", &json!({})), Ok(()));
    }

    #[test]
    fn nothing_in_an_area_works_without_seeing_it() {
        // Otherwise an empty update would read a task out ("Updated #4 Rent
        // due Fri"), and a find that matches or not would read a note.
        let mut s = everything();
        s.tasks_read = false;
        for action in ["add", "update", "delete", "list"] {
            assert_eq!(check(&s, "tasks", &json!({"action": action})), Err(Refused::Denied("seeing tasks")), "{action}");
        }
        assert_eq!(check(&s, "calendar", &json!({"action": "update"})), Ok(()));
        s.notes_read = false;
        for action in ["edit", "link", "move", "delete"] {
            assert_eq!(check(&s, "notes", &json!({"action": action})), Err(Refused::Denied("reading notes")), "{action}");
        }
        for p in Perm::ALL {
            assert_eq!(p.read().area(), p.area());
            assert!(matches!(p.read(), Perm::TasksRead | Perm::CalendarRead | Perm::NotesRead));
        }
    }

    #[test]
    fn turned_off_refuses_everything_and_the_agenda_needs_something_to_show() {
        let off = McpSettings { enabled: false, ..everything() };
        for tool in ["agenda", "tasks", "notes", "calendar", "anything"] {
            assert_eq!(check(&off, tool, &json!({"action": "list"})), Err(Refused::Off), "{tool}");
        }
        let mut s = everything();
        s.tasks_read = false;
        assert_eq!(check(&s, "agenda", &json!({})), Ok(()));
        s.calendar_read = false;
        assert!(matches!(check(&s, "agenda", &json!({})), Err(Refused::Denied(_))));
    }

    #[test]
    fn a_settings_file_without_permissions_gets_the_recommended_ones() {
        let s: McpSettings = serde_json::from_str(r#"{"tasks_delete": true, "unknown": 1}"#).unwrap();
        assert_eq!(s, McpSettings { tasks_delete: true, ..McpSettings::default() });
        let off: crate::model::Settings = serde_json::from_str(r#"{"mcp": {"enabled": false}}"#).unwrap();
        assert!(!off.mcp.enabled && off.mcp.tasks_read);
        assert_eq!(off.mcp, McpSettings::default());
        // Permissions that came later go by what the file says of changes.
        let read = |mcp: &str| serde_json::from_str::<crate::model::Settings>(&format!(r#"{{"mcp": {mcp}}}"#)).unwrap().mcp;
        let looks = read(r#"{"tasks_change": false}"#);
        assert!(!looks.tasks_archive && !looks.tasks_focus && !looks.calendar_archive);
        assert!(read(r#"{"calendar_change": true}"#).calendar_archive);
        let own = read(r#"{"tasks_change": false, "tasks_focus": true, "calendar_change": true, "calendar_archive": false}"#);
        assert!(!own.tasks_archive && own.tasks_focus && !own.calendar_archive);
    }
}

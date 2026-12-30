//! The commands: what the app can do that isn't about one thing in it.

use std::borrow::Cow;

use super::*;
use crate::model::{SortBy, ThemeChoice, ViewMode};
use crate::notes::ui::Template;
use crate::pomodoro::Phase;
use crate::shortcuts::Action as Shortcut;

pub(super) struct CmdInfo {
    pub cmd: Cmd,
    pub label: Cow<'static, str>,
    pub keywords: &'static str,
    pub icon: &'static str,
    pub detail: String,
    pub hint: String,
}

fn view_label(v: ViewMode) -> &'static str {
    match v {
        ViewMode::List => "View: List",
        ViewMode::Kanban => "View: Board",
        ViewMode::Matrix => "View: Matrix (Eisenhower)",
        ViewMode::Calendar => "View: Calendar",
        ViewMode::Plan => "View: Plan (day, week, month)",
    }
}

fn theme_label(t: ThemeChoice) -> &'static str {
    match t {
        ThemeChoice::Dark => "Theme: Dark",
        ThemeChoice::Light => "Theme: Light",
        ThemeChoice::System => "Theme: Follow system",
    }
}

fn sort_label(s: SortBy) -> &'static str {
    match s {
        SortBy::Manual => "Sort by: Manual order",
        SortBy::Due => "Sort by: Due date",
        SortBy::Priority => "Sort by: Priority",
        SortBy::Title => "Sort by: Title",
        SortBy::Created => "Sort by: Date created",
    }
}

/// Folder a new list should go into for the current selection.
pub(super) fn context_folder(st: &AppState) -> Option<Id> {
    match &st.selection {
        Selection::Folder(f) if st.store.folder(*f).is_some() => Some(*f),
        Selection::List(l) | Selection::TaskFolder { list: l, .. } => st.store.list(*l).and_then(|l| l.folder).filter(|f| st.store.folder(*f).is_some()),
        _ => None,
    }
}

pub(super) fn quoted(s: &str, max: usize) -> String {
    format!("\u{201c}{}\u{201d}", crate::widgets::ellipsize(s, max))
}

/// All commands available right now, in their natural order.
pub(super) fn commands(st: &AppState) -> Vec<CmdInfo> {
    let keys = |a: Shortcut| st.keymap.hint(a);
    let mut v: Vec<CmdInfo> = Vec::with_capacity(40);
    let mut push = |cmd: Cmd, label: Cow<'static, str>, keywords: &'static str, icon: &'static str, detail: String, hint: String| {
        v.push(CmdInfo { cmd, label, keywords, icon, detail, hint });
    };
    let none = String::new;
    push(Cmd::NewTask, "New task".into(), "add create todo item quick", "+", none(), keys(Shortcut::NewTask));
    push(Cmd::NewNote, "New note".into(), "add create markdown write page document", "\u{1f4dd}", none(), keys(Shortcut::NewNote));
    push(Cmd::Daily, "Today\u{2019}s note".into(), "daily note journal diary new open day log", "\u{1f4dd}", none(), none());
    for t in Template::ALL.into_iter().filter(|t| *t != Template::Blank) {
        push(Cmd::Template(t), format!("New {}", t.label().to_lowercase()).into(), "create note template class course minutes planning", "\u{1f4dd}", none(), none());
    }
    push(Cmd::NewFile, "New file anywhere…".into(), "create document save folder outside desktop txt md tex", "+", none(), none());
    push(Cmd::OpenFile, "Open file\u{2026}".into(), "document load folder outside edit anywhere txt md tex", "\u{1f4c2}", none(), keys(Shortcut::OpenFile));
    for s in Smart::ALL {
        let kw = match s {
            Smart::Today => "smart list due now overdue",
            Smart::Upcoming => "smart list upcoming week soon",
            Smart::All => "smart list everything open",
            Smart::Important => "smart list starred flagged priority",
            Smart::Someday => "smart list no date unscheduled later maybe",
            Smart::Completed => "smart list done finished history",
        };
        let detail = if st.selection == Selection::Smart(s) { "current".to_string() } else { none() };
        push(Cmd::Go(s), format!("Go to {}", s.label()).into(), kw, s.icon(), detail, none());
    }
    let focus = &st.pomodoro;
    if !st.settings.focus_timer {
        // Turned off in Settings: no focus commands.
    } else if focus.is_active() {
        if focus.is_paused() {
            push(Cmd::ResumeFocus, "Resume focus timer".into(), "pomodoro continue unpause", "\u{25b6}", none(), none());
        } else {
            push(Cmd::PauseFocus, "Pause focus timer".into(), "pomodoro hold", "\u{23f8}", none(), none());
        }
        let skip: &'static str = if focus.phase == Phase::Work { "Skip to break" } else { "Skip break, start focusing" };
        push(Cmd::SkipFocus, skip.into(), "pomodoro next phase timer", "\u{23ed}", none(), none());
        push(Cmd::StopFocus, "Stop focus timer".into(), "pomodoro cancel end", "\u{23f9}", none(), none());
    } else {
        let detail = st.selected_task.and_then(|id| st.store.task(id)).map(|t| format!("on {}", quoted(&t.title, 32)));
        push(
            Cmd::StartFocus,
            "Start focus timer".into(),
            "pomodoro timer concentrate session work",
            "\u{23f1}",
            detail.unwrap_or_default(),
            none(),
        );
    }
    for vm in ViewMode::ALL {
        let kw = match vm {
            ViewMode::List => "layout rows",
            ViewMode::Kanban => "layout kanban columns status",
            ViewMode::Matrix => "layout eisenhower urgent important quadrant priority",
            ViewMode::Calendar => "layout month week schedule dates",
            ViewMode::Plan => "layout planner daily weekly monthly plan day agenda today",
        };
        let detail = if st.view() == vm { "current".to_string() } else { none() };
        push(Cmd::View(vm), view_label(vm).into(), kw, "\u{25a3}", detail, keys(Shortcut::View(vm)));
    }
    let folder_name = context_folder(st).and_then(|f| st.store.folder(f)).map(|f| format!("in {}", f.name));
    push(Cmd::NewList, "New list".into(), "add create project class course", "+", folder_name.unwrap_or_default(), none());
    push(Cmd::NewFolder, "New folder".into(), "add create group area", "\u{1f4c1}", none(), none());
    if let Some(l) = st.selection.within_list().and_then(|l| st.store.list(l)) {
        push(Cmd::NewTaskFolder, "New folder in this list".into(), "add create section group", "\u{1f4c1}", format!("in {}", l.name), none());
    }
    let completed: &'static str =
        if st.show_completed_setting() { "Hide completed tasks" } else { "Show completed tasks" };
    push(Cmd::ToggleCompleted, completed.into(), "toggle done finished checked", "\u{2714}", none(), none());
    for t in [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System] {
        let icon = match t {
            ThemeChoice::Dark => "\u{1f319}",
            ThemeChoice::Light => "\u{2600}",
            ThemeChoice::System => "\u{1f5a5}",
        };
        let detail = if st.settings.theme == t { "current".to_string() } else { none() };
        push(Cmd::Theme(t), theme_label(t).into(), "appearance colors colours mode night day auto", icon, detail, none());
    }
    for s in SortBy::ALL {
        let detail = if st.sort() == s { "current".to_string() } else { none() };
        push(Cmd::Sort(s), sort_label(s).into(), "order arrange", "\u{1f503}", detail, none());
    }
    let fm: &'static str = if st.focus_mode { "Exit focus mode" } else { "Enter focus mode" };
    push(Cmd::FocusMode, fm.into(), "zen distraction free hide sidebar toggle", "\u{2728}", none(), keys(Shortcut::FocusMode));
    let split: &'static str = if st.split.on() { "Close split screen" } else { "Split screen" };
    push(Cmd::SplitScreen, split.into(), "side by side two panes beside half divide window", "\u{25eb}", none(), keys(Shortcut::SplitScreen));
    if st.split.on() {
        push(Cmd::SwitchPane, "Go to the other pane".into(), "split screen side next half focus switch", "\u{25eb}", none(), keys(Shortcut::SwitchPane));
        push(Cmd::SwapPanes, "Swap the panes\u{2019} sides".into(), "split screen left right exchange", "\u{25eb}", none(), none());
    }
    push(Cmd::GoTasks, "Go to Tasks".into(), "section todos switch", "\u{2714}", none(), keys(Shortcut::GoToTasks));
    push(Cmd::GoNotes, "Go to Notes".into(), "section notebooks markdown switch", "\u{1f4dd}", none(), keys(Shortcut::GoToNotes));
    push(Cmd::TasksHome, "Tasks home".into(), "overview dashboard start today week lists", "\u{1f3e0}", none(), keys(Shortcut::TasksHome));
    push(Cmd::CalendarHome, "Calendar home".into(), "overview dashboard start agenda today week upcoming", "\u{1f3e0}", none(), keys(Shortcut::CalendarHome));
    push(Cmd::NotesHome, "Notes home".into(), "all recent pinned starred notes notebooks overview start", "\u{1f3e0}", none(), keys(Shortcut::NotesHome));
    push(Cmd::Graph, "Show note graph".into(), "map links connections backlinks network web mind brain", "\u{1f578}", none(), keys(Shortcut::Graph));
    push(Cmd::Trash, "Open Trash".into(), "deleted tasks lists notes folders events calendars restore recover undelete empty bin", "\u{1f5d1}", none(), none());
    push(Cmd::GoCalendar, "Go to Calendar".into(), "section schedule week month day agenda switch", "\u{1f4c5}", none(), keys(Shortcut::GoToCalendar));
    push(Cmd::NewEvent, "New event".into(), "add create class appointment meeting lecture calendar", "+", none(), keys(Shortcut::NewEvent));
    push(Cmd::ImportCalendar, "Import calendar file\u{2026}".into(), "ics ical open load google outlook apple", "\u{2b07}", none(), none());
    push(Cmd::SubscribeCalendar, "Subscribe to a calendar by link\u{2026}".into(), "ics ical webcal url google outlook icloud canvas sync feed", "\u{1f517}", none(), none());
    push(Cmd::ExportCalendar, "Export calendar\u{2026}".into(), "ics ical save share google outlook apple backup", "\u{2b06}", none(), none());
    push(Cmd::BarSettings, "Customize the command bar".into(), "palette search launcher aliases favourites preferences options order", "\u{2699}", none(), none());
    push(Cmd::Help, "What can I type here?".into(), "help examples command bar tips learn how syntax", "?", none(), "?".into());
    push(Cmd::Settings, "Settings".into(), "preferences options configure", "\u{2699}", none(), keys(Shortcut::Settings));
    push(Cmd::Customize, "Customize sidebar and toolbar".into(), "layout sections hide show reorder items tools preferences", "\u{2699}", none(), none());
    push(Cmd::Shortcuts, "Keyboard shortcuts".into(), "keys hotkeys help cheatsheet customize shortcuts change rebind remap preferences", "\u{2328}", none(), keys(Shortcut::Help));
    push(Cmd::CheckUpdates, "Check for updates".into(), "update upgrade new version release install download latest", "\u{2b07}", none(), none());
    push(Cmd::SaveNow, "Save now".into(), "write disk sync", "\u{1f4be}", none(), keys(Shortcut::Save));
    push(Cmd::ReloadNotes, "Reload notes from disk".into(), "rescan refresh files sync", "\u{1f504}", none(), none());
    if let Some(doc) = st.outside.as_ref() {
        let label = format!("Print {}\u{2026}", quoted(doc.label(), 40));
        push(Cmd::PrintNote, label.into(), "printer paper pdf save export", "\u{1f5a8}", none(), keys(Shortcut::PrintNote));
    }
    if let Some(note) = st.open_note.as_ref() {
        let label = format!("Version history of {}", quoted(note.title(), 40));
        push(Cmd::NoteHistory, label.into(), "versions earlier previous restore revisions changes undo", "\u{1f552}", none(), keys(Shortcut::VersionHistory));
        let marks = &st.notes.marks;
        let label = format!("{} {}", if marks.is_pinned(&note.rel) { "Unpin" } else { "Pin" }, quoted(note.title(), 40));
        push(Cmd::PinNote, label.into(), "top keep first sidebar note", "\u{1f4cc}", none(), keys(Shortcut::PinNote));
        let label = format!("{} {}", if marks.is_starred(&note.rel) { "Unstar" } else { "Star" }, quoted(note.title(), 40));
        push(Cmd::StarNote, label.into(), "starred favorite favourite bookmark sidebar note", "\u{2605}", none(), keys(Shortcut::StarNote));
        if st.settings.drawing.on && note.format().editing(st.settings.markdown_in_text) == crate::notes::format::Format::Markdown {
            let label = format!("New drawing in {}", quoted(note.title(), 40));
            push(Cmd::InsertDrawing, label.into(), "draw sketch pen canvas picture insert", "\u{270f}", none(), keys(Shortcut::InsertDrawing));
        }
        let label = format!("Print {}\u{2026}", quoted(note.title(), 40));
        push(Cmd::PrintNote, label.into(), "printer paper pdf save export", "\u{1f5a8}", none(), keys(Shortcut::PrintNote));
    }
    v
}

/// Whether a command belongs to a section that is turned off.
pub(super) fn cmd_available(st: &AppState, c: Cmd) -> bool {
    let tasks = st.settings.tasks_section;
    let notes = st.settings.notes_section;
    match c {
        Cmd::Go(_) | Cmd::View(_) | Cmd::NewTask | Cmd::NewList | Cmd::NewFolder | Cmd::NewTaskFolder | Cmd::ToggleCompleted | Cmd::Sort(_) | Cmd::GoTasks | Cmd::TasksHome => tasks,
        Cmd::NewNote | Cmd::Daily | Cmd::Template(_) | Cmd::NewFile | Cmd::OpenFile | Cmd::GoNotes | Cmd::NotesHome | Cmd::Graph | Cmd::ReloadNotes | Cmd::NoteHistory | Cmd::PrintNote | Cmd::InsertDrawing | Cmd::PinNote | Cmd::StarNote => notes,
        Cmd::GoCalendar | Cmd::CalendarHome | Cmd::NewEvent | Cmd::ImportCalendar | Cmd::SubscribeCalendar | Cmd::ExportCalendar => st.settings.calendar_section,
        _ => true,
    }
}

/// Commands suggested for an empty query.
pub(super) fn is_suggested(c: Cmd) -> bool {
    matches!(
        c,
        Cmd::NewTask
            | Cmd::NewNote
            | Cmd::Go(Smart::Today)
            | Cmd::Go(Smart::Upcoming)
            | Cmd::StartFocus
            | Cmd::PauseFocus
            | Cmd::ResumeFocus
            | Cmd::StopFocus
    )
}


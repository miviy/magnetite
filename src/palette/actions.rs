//! What Enter, the actions list and the plain-language requests do.

use chrono::{Days, Duration, NaiveDate, NaiveTime};

use super::ask::When;
use super::commands::context_folder;
use super::*;
use crate::model::{Priority, Status};
use crate::notes::ui::NewItem;
use crate::pomodoro;
use crate::settings_ui::{self, options, SettingsTab};
use crate::views::calendar::{self, editor::NewAt, planner};
use crate::widgets::{ellipsize, friendly_date, friendly_time};

/// Something that can be done to a result.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Act {
    /// What Enter does.
    Open,
    Beside,
    ToggleDone,
    /// Choose a day.
    PickDue,
    Due(Option<(NaiveDate, Option<NaiveTime>)>),
    /// Choose a list.
    PickPlace,
    MoveTo(TaskPlace),
    Priority(Priority),
    Important,
    Focus,
    /// Copy its name, its value or its link.
    Copy,
    CopyLink,
    Duplicate,
    Delete,
    Pin,
    Star,
    Reveal,
    NewTaskIn,
    NewNoteIn,
    Favourite,
    ShowSetting,
    ResetSetting,
    /// Make it and open it, or make it and stay, whichever Enter doesn't.
    MakeOther,
    /// Put the answer in the bar, to go on with it.
    Continue,
}

/// What the bar does after something was done.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum After {
    Close,
    /// Stay as it is, with the results up to date.
    Stay,
    /// Leave the page of actions or choices.
    Back,
    Push(Page),
    /// Type this in the bar.
    Type(String),
}

impl Target {
    /// What can be done to it: first what Enter does, then what Enter does
    /// with Ctrl or Command.
    pub(super) fn acts(&self, st: &AppState) -> Vec<Act> {
        let mut v = vec![Act::Open];
        match self {
            Target::Task(id) => {
                let Some(t) = st.store.task(*id) else { return Vec::new() };
                v.extend([Act::ToggleDone, Act::PickDue, Act::PickPlace, Act::Important]);
                v.extend([Priority::High, Priority::Medium, Priority::Low, Priority::None].into_iter().filter(|p| *p != t.priority).map(Act::Priority));
                if st.settings.focus_timer && !t.is_done() {
                    v.push(Act::Focus);
                }
                v.extend([Act::Copy, Act::Duplicate, Act::Delete]);
            }
            Target::Event(id, _) => {
                let Some(e) = st.events.event(*id) else { return Vec::new() };
                v.push(Act::Copy);
                if !st.events.is_read_only(e.calendar) {
                    v.extend([Act::PickDue, Act::Delete]);
                }
            }
            Target::Note(_) => v.extend([Act::Beside, Act::Pin, Act::Star, Act::CopyLink, Act::Copy, Act::Reveal, Act::Delete]),
            Target::NoteLine(..) => v.extend([Act::Beside, Act::Copy, Act::CopyLink]),
            Target::Dir(_) => v.extend([Act::NewNoteIn, Act::Reveal, Act::Delete]),
            Target::List(_) | Target::Folder(_) | Target::TaskFolder(..) | Target::Tag(_) => v.push(Act::NewTaskIn),
            Target::Smart(_) | Target::Tab(_) => {}
            Target::Setting(ix) => {
                v.push(Act::ShowSetting);
                if options::default(*ix).is_some() {
                    v.push(Act::ResetSetting);
                }
            }
            Target::SetTo(..) => v.push(Act::ShowSetting),
            Target::Make(make) => {
                if !matches!(make, Make::List(_) | Make::Folder(_) | Make::Notebook(_)) {
                    v.push(Act::MakeOther);
                }
                return v;
            }
            Target::Answer(_) => {
                v.push(Act::Continue);
                return v;
            }
            Target::Cmd(_) => {}
            Target::Act(..) | Target::Example(_) => return v,
        }
        if self.key().is_some() {
            v.push(Act::Favourite);
        }
        v
    }
}

impl Act {
    pub(super) fn label(&self, st: &AppState, on: &Target) -> String {
        let task = |f: fn(&crate::model::Task) -> bool| matches!(on, Target::Task(id) if st.store.task(*id).is_some_and(f));
        let note = |f: fn(&crate::notes::marks::NoteMarks, &str) -> bool| matches!(on, Target::Note(rel) if f(&st.notes.marks, rel));
        match self {
            Act::Open => match on {
                Target::Cmd(_) | Target::Act(..) => "Run",
                Target::Answer(_) => "Copy",
                Target::Make(_) => "Create",
                Target::SetTo(..) => "Change",
                Target::Example(_) => "Try it",
                Target::Setting(ix) => match options::kind(*ix) {
                    Some(options::Kind::Switch { get, .. }) => {
                        if get(&st.settings) { "Turn off" } else { "Turn on" }
                    }
                    Some(_) => "Change",
                    None => "Open",
                },
                _ => "Open",
            }
            .into(),
            Act::Beside => "Open beside".into(),
            Act::ToggleDone => if task(crate::model::Task::is_done) { "Reopen" } else { "Complete" }.into(),
            Act::PickDue => if matches!(on, Target::Event(..)) { "Move to another day\u{2026}" } else { "Change due date\u{2026}" }.into(),
            Act::Due(None) => "Remove due date".into(),
            Act::Due(Some((d, time))) => {
                let mut s = format!("{} {}", if matches!(on, Target::Event(..)) { "Move to" } else { "Due" }, friendly_date(*d, st.today));
                if let Some(t) = time {
                    s.push_str(&format!(" {}", friendly_time(*t)));
                }
                s
            }
            Act::PickPlace => "Move to list\u{2026}".into(),
            Act::MoveTo(place) => format!("Move to {}", st.store.place_path(*place)),
            Act::Priority(Priority::None) => "Clear priority".into(),
            Act::Priority(p) => format!("Set {} priority", p.label().to_lowercase()),
            Act::Important => if task(|t| t.important) { "Not important" } else { "Mark important" }.into(),
            Act::Focus => "Start focus timer".into(),
            Act::Copy => match on {
                Target::NoteLine(..) => "Copy this line",
                _ => "Copy name",
            }
            .into(),
            Act::CopyLink => "Copy link for notes".into(),
            Act::Duplicate => "Duplicate".into(),
            Act::Delete => if matches!(on, Target::Task(_) | Target::Event(..)) { "Delete" } else { "Move to trash\u{2026}" }.into(),
            Act::Pin => if note(|m, rel| m.is_pinned(rel)) { "Unpin" } else { "Pin" }.into(),
            Act::Star => if note(|m, rel| m.is_starred(rel)) { "Unstar" } else { "Star" }.into(),
            Act::Reveal => "Show in file manager".into(),
            Act::NewTaskIn => "New task here".into(),
            Act::NewNoteIn => "New note here".into(),
            Act::Favourite => {
                let on = on.key().is_some_and(|k| st.settings.command_bar.favourites.contains(&k));
                if on { "Remove from favourites" } else { "Add to favourites" }.into()
            }
            Act::ShowSetting => "Show in Settings".into(),
            Act::ResetSetting => match on {
                Target::Setting(ix) => match (options::kind(*ix), options::default(*ix)) {
                    (Some(kind), Some(v)) => format!("Back to {}", options::name(kind, v)),
                    _ => "Reset".into(),
                },
                _ => "Reset".into(),
            },
            Act::MakeOther => {
                let opens = matches!(on, Target::Make(m) if m.opens(st));
                if opens { "Create and stay here" } else { "Create and open" }.into()
            }
            Act::Continue => "Keep calculating".into(),
        }
    }

    pub(super) fn icon(&self) -> crate::icons::Icon {
        use crate::icons::Icon as I;
        match self {
            Act::Open => I::Forward,
            Act::Beside => I::Split,
            Act::ToggleDone => I::Check,
            Act::PickDue | Act::Due(_) => I::Calendar,
            Act::PickPlace | Act::MoveTo(_) => I::Folder,
            Act::Priority(_) => I::Flag,
            Act::Important | Act::Star | Act::Favourite => I::Star,
            Act::Focus => I::Timer,
            Act::Copy | Act::Duplicate => I::Copy,
            Act::CopyLink => I::Link,
            Act::Delete => I::Trash,
            Act::Pin => I::Pushpin,
            Act::Reveal => I::NewFolder,
            Act::NewTaskIn | Act::NewNoteIn | Act::MakeOther => I::Plus,
            Act::ShowSetting => I::Gear,
            Act::ResetSetting => I::History,
            Act::Continue => I::Hash,
        }
    }
}

/// Do what Enter does.
pub(super) fn activate(ctx: &egui::Context, st: &mut AppState, target: &Target) -> After {
    match target {
        Target::Cmd(Cmd::Help) => return After::Type("?".into()),
        Target::Cmd(c) => run_command(st, *c),
        Target::Smart(s) => go_tasks(st, Selection::Smart(*s)),
        Target::List(id) => {
            if st.store.list(*id).is_some() {
                go_tasks(st, Selection::List(*id));
            }
        }
        Target::Folder(id) => {
            if st.store.folder(*id).is_some() {
                go_tasks(st, Selection::Folder(*id));
            }
        }
        Target::TaskFolder(list, folder) => {
            if st.store.task_folder(*list, *folder).is_some() {
                go_tasks(st, Selection::TaskFolder { list: *list, folder: *folder });
            }
        }
        Target::Tag(tag) => go_tasks(st, Selection::Tag(tag.clone())),
        Target::Task(id) => open_task(st, *id),
        Target::Event(id, at) => open_event_at(st, *id, *at),
        Target::Note(rel) => {
            st.open_note(rel);
        }
        Target::Dir(rel) => {
            st.section = Section::Notes;
            st.notes_ui.request_home = Some(rel.clone());
        }
        Target::NoteLine(rel, line) => {
            crate::notes::ui::open_note_then(st, rel, |st| {
                if let Some(note) = &st.open_note {
                    let offset = note.text.split_inclusive('\n').take(line.saturating_sub(1))
                        .map(|s| s.chars().count()).sum();
                    crate::notes::editor::jump_to(&mut st.editor, offset);
                }
            });
        }
        Target::Tab(tab) => settings_ui::open_tab(st, *tab),
        Target::Setting(ix) => match options::kind(*ix) {
            Some(options::Kind::Switch { get, .. }) => {
                let on = !get(&st.settings);
                if let Err(why) = options::set(ctx, st, *ix, options::Value::On(on)) {
                    st.toast(why);
                }
                return After::Stay;
            }
            Some(_) => return After::Push(Page::Values(*ix)),
            None => options::open(ctx, st, *ix),
        },
        Target::SetTo(ix, value) => match options::set(ctx, st, *ix, *value) {
            Ok(()) => {
                let shown = options::shown(*ix, &st.settings).unwrap_or_default();
                let label = options::rows().nth(*ix).map_or("", |r| r.label);
                st.toast_ok(format!("{label}: {shown}"));
            }
            Err(why) => {
                st.toast(why);
                return After::Stay;
            }
        },
        Target::Answer(a) => {
            ctx.copy_text(a.copy.clone());
            st.toast_ok(format!("Copied {}", ellipsize(&a.copy, 40)));
        }
        Target::Make(make) => create(st, make, make.opens(st)),
        Target::Example(text) => return After::Type(text.clone()),
        Target::Act(on, act) => return perform(ctx, st, on, act),
    }
    After::Close
}

/// Do `act` to `on`.
pub(super) fn perform(ctx: &egui::Context, st: &mut AppState, on: &Target, act: &Act) -> After {
    match (act, on) {
        (Act::Open, _) => return activate(ctx, st, on),
        (Act::Beside, Target::Note(rel) | Target::NoteLine(rel, _)) => st.split.ask(Request::OpenBeside(rel.clone())),
        (Act::ToggleDone, Target::Task(id)) => {
            if let Some(t) = st.store.task(*id) {
                let (done, title) = (t.is_done(), ellipsize(&t.title, 40));
                // A repeating task moves on to its next day instead.
                if st.store.set_status(*id, if done { Status::Todo } else { Status::Done }) {
                    crate::views::list::toast_next_occurrence(st, *id);
                    return After::Stay;
                }
                st.toast_ok(format!("{} \u{201c}{title}\u{201d}", if done { "Reopened" } else { "Completed" }));
            }
            return After::Stay;
        }
        (Act::PickDue, _) => return After::Push(Page::Due(Box::new(on.clone()))),
        (Act::PickPlace, Target::Task(id)) => return After::Push(Page::Places(*id)),
        (Act::Due(due), Target::Task(id)) => reschedule(st, *id, *due),
        (Act::Due(Some((day, time))), Target::Event(id, at)) => move_event(st, *id, *at, *day, *time),
        (Act::MoveTo(place), Target::Task(id)) => {
            if st.store.move_task(*id, *place) {
                st.toast_ok(format!("Moved to {}", st.store.place_name(*place)));
            }
        }
        (Act::Priority(p), Target::Task(id)) => {
            if let Some(t) = st.store.task_mut(*id) {
                t.priority = *p;
                let title = ellipsize(&t.title, 40);
                st.toast_ok(format!("{} for \u{201c}{title}\u{201d}", if *p == Priority::None { "No priority".into() } else { format!("{} priority", p.label()) }));
            }
        }
        (Act::Important, Target::Task(id)) => {
            if let Some(t) = st.store.task_mut(*id) {
                t.important = !t.important;
                let (on, title) = (t.important, ellipsize(&t.title, 40));
                st.toast_ok(format!("\u{201c}{title}\u{201d} is {}", if on { "important" } else { "no longer important" }));
            }
        }
        (Act::Focus, Target::Task(id)) => pomodoro::start_for_task(st, *id),
        (Act::Copy, _) => {
            let text = match on {
                Target::Task(id) => st.store.task(*id).map(|t| t.title.clone()),
                Target::Event(id, _) => st.events.event(*id).map(|e| e.title.clone()),
                Target::Note(rel) | Target::Dir(rel) => Some(st.notes.label(rel).into_owned()),
                Target::NoteLine(rel, line) => note_line(st, rel, *line),
                _ => None,
            };
            if let Some(text) = text {
                ctx.copy_text(text);
                st.toast("Copied");
            }
        }
        (Act::CopyLink, Target::Note(rel) | Target::NoteLine(rel, _)) => {
            let path = rel.strip_suffix(".md").unwrap_or(rel);
            let dest = crate::notes::links::encode_wiki(path);
            // A file named otherwise shows its title, as in the editor.
            ctx.copy_text(match st.notes.titles.get(rel) {
                Some(title) => format!("[[{dest}|{}]]", crate::notes::links::label_for(title, "")),
                None => format!("[[{dest}]]"),
            });
            st.toast("Link copied. Paste it into a note.");
        }
        (Act::Duplicate, Target::Task(id)) => {
            if let Some(copy) = st.store.duplicate_task(*id) {
                open_task(st, copy);
            }
        }
        (Act::Delete, Target::Task(id)) => st.delete_task_with_undo(*id),
        (Act::Delete, Target::Event(id, at)) => {
            if let Some(at) = to_change(st, *id, *at) {
                planner::change_event(st, *id, at, planner::Change::Delete);
            }
        }
        (Act::Delete, Target::Note(rel) | Target::Dir(rel)) => crate::notes::ui::ask_to_delete(st, rel),
        (Act::Pin, Target::Note(rel)) => {
            let on = !st.notes.marks.is_pinned(rel);
            crate::notes::ui::starred::pin(st, rel, on);
        }
        (Act::Star, Target::Note(rel)) => {
            let on = !st.notes.marks.is_starred(rel);
            crate::notes::ui::starred::star(st, rel, on);
        }
        (Act::Reveal, Target::Note(rel) | Target::Dir(rel)) => crate::notes::ui::reveal(st, rel),
        (Act::NewTaskIn, _) => {
            activate(ctx, st, on);
            st.focus_quick_add = true;
        }
        (Act::NewNoteIn, Target::Dir(rel)) => {
            st.section = Section::Notes;
            st.notes_ui.request_new = Some(NewItem::Note(Some(rel.clone())));
        }
        (Act::Favourite, _) => {
            if let Some(key) = on.key() {
                let v = &mut st.settings.command_bar.favourites;
                if let Some(i) = v.iter().position(|k| *k == key) {
                    v.remove(i);
                    st.toast("Removed from favourites");
                } else if v.len() < config::MAX_FAVOURITES {
                    v.push(key);
                    st.toast_ok("Added to favourites. It shows when the bar is empty.");
                } else {
                    st.toast("The favourites are full. Remove one first.");
                }
                st.settings_dirty = true;
            }
            return After::Back;
        }
        (Act::ShowSetting, Target::Setting(ix) | Target::SetTo(ix, _)) => options::open(ctx, st, *ix),
        (Act::ResetSetting, Target::Setting(ix)) => {
            if let Some(v) = options::default(*ix) {
                if let Err(why) = options::set(ctx, st, *ix, v) {
                    st.toast(why);
                }
            }
            return After::Back;
        }
        (Act::MakeOther, Target::Make(make)) => create(st, make, !make.opens(st)),
        (Act::Continue, Target::Answer(a)) => return After::Type(format!("{} ", a.copy)),
        _ => return After::Stay,
    }
    After::Close
}

/// The whole line of a note, as it is now.
fn note_line(st: &AppState, rel: &str, line: usize) -> Option<String> {
    let nth = |text: &str| text.lines().nth(line.checked_sub(1)?).map(|l| l.trim().to_owned());
    match st.open_note.as_ref().filter(|n| n.rel == rel) {
        Some(n) => nth(&n.text),
        None => nth(&st.notes.read(rel).ok()?),
    }
}

fn reschedule(st: &mut AppState, id: Id, due: Option<(NaiveDate, Option<NaiveTime>)>) {
    let Some(t) = st.store.task(id) else { return };
    let (title, had) = (ellipsize(&t.title, 40), t.due_time);
    match due {
        Some((day, time)) => {
            calendar::set_due(st, id, day, time.or(had));
            let at = time.or(had).map(|t| format!(" {}", friendly_time(t))).unwrap_or_default();
            st.toast_ok(format!("\u{201c}{title}\u{201d} is due {}{at}", friendly_date(day, st.today)));
        }
        None => {
            if st.store.task_mut(id).is_some_and(calendar::unschedule) {
                st.toast_ok(format!("\u{201c}{title}\u{201d} has no due date"));
            }
        }
    }
}

/// The day of the event that was shown, or when it next is, with the calendar showing if it repeats: that
/// asks which of its days to change.
fn to_change(st: &mut AppState, id: Id, at: Option<NaiveDateTime>) -> Option<NaiveDateTime> {
    let e = st.events.event(id)?;
    let at = occurrence(e, at, st.now);
    if e.repeat.is_some() {
        open_event_at(st, id, Some(at));
    }
    Some(at)
}

fn move_event(st: &mut AppState, id: Id, at: Option<NaiveDateTime>, day: NaiveDate, time: Option<NaiveTime>) {
    let Some(at) = to_change(st, id, at) else { return };
    let Some(e) = st.events.event(id) else { return };
    let (title, repeats) = (ellipsize(&e.title, 40), e.repeat.is_some());
    let change = match time {
        Some(t) if e.all_day => planner::Change::Retime(day.and_time(t), false),
        time => planner::Change::Move(day.and_time(time.unwrap_or(at.time()))),
    };
    let read_only = st.events.is_read_only(e.calendar);
    planner::change_event(st, id, at, change);
    if !repeats && !read_only {
        st.toast_ok(format!("Moved \u{201c}{title}\u{201d} to {}", friendly_date(day, st.today)));
    }
}

/// The day a request names for something now on `now`.
pub(super) fn resolve(when: When, now: Option<NaiveDate>, today: NaiveDate) -> Option<(NaiveDate, Option<NaiveTime>)> {
    match when {
        When::On(day, time) => Some((day, time)),
        When::Later(days) => Some((now.unwrap_or(today).max(today).checked_add_days(Days::new(u64::try_from(days).ok()?))?, None)),
    }
}

// ---------------------------------------------------------------------------
// Making things
// ---------------------------------------------------------------------------

/// Something to make from what was typed.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Make {
    /// Read as the add-task box reads it, for this list if one was named.
    Task(String, Option<TaskPlace>),
    Event(String),
    /// Its title, and the folder it goes in (`None`: where new notes go).
    Note(String, Option<String>),
    List(String),
    Folder(String),
    Notebook(String),
}

impl Make {
    fn opens(&self, st: &AppState) -> bool {
        match self {
            // There is more to write.
            Make::Note(..) => true,
            Make::Task(..) | Make::Event(_) => st.settings.command_bar.open_created,
            _ => true,
        }
    }
}

/// The folder Settings name for new notes, while it is there.
pub(super) fn note_folder(st: &AppState) -> Option<String> {
    let wanted = st.settings.command_bar.notebook.as_str();
    (!wanted.is_empty() && st.notes.entries.iter().any(|e| e.is_dir && e.rel == wanted)).then(|| wanted.to_owned())
}

/// Where in the calendar the text goes when it doesn't say. A time that has
/// passed today is tomorrow's, unless the text says today.
pub(super) fn event_slot(st: &AppState, text: &str) -> NewAt {
    use crate::quickadd::{self, Detail};
    let at = egui::Pos2::ZERO;
    let p = quickadd::parse(text, st.now, st.settings.week_starts_monday);
    let Some(d) = calendar::editor::parse_event(text, &NewAt::all_day(st.today, at), st.settings.week_starts_monday, st.settings.calendar_event_minutes) else {
        return planner::default_new(st, st.today, at);
    };
    let day_said = p.sources.iter().any(|(s, _)| *s == Detail::Due);
    if d.all_day && !day_said && d.repeat.is_none() {
        return planner::default_new(st, st.today, at);
    }
    if !d.all_day && !day_said && d.repeat.is_none() && d.start <= st.now {
        return NewAt::all_day(st.today + Duration::days(1), at);
    }
    NewAt::all_day(st.today, at)
}

fn create(st: &mut AppState, make: &Make, open: bool) {
    match make {
        Make::Task(text, place) => {
            let parsed = crate::quickadd::parse(text, st.now, st.settings.week_starts_monday);
            let id = crate::quickadd::apply_to(st, parsed, *place);
            if open {
                open_task(st, id);
            }
        }
        Make::Event(text) => {
            let at = event_slot(st, text);
            if let Some(id) = calendar::editor::add_from_text(st, at, text, None) {
                if open {
                    open_event(st, id);
                }
            }
        }
        Make::Note(title, folder) => {
            let folder = folder.clone().or_else(|| note_folder(st));
            if open {
                st.section = Section::Notes;
                st.notes_ui.request_new = Some(NewItem::Titled(folder, title.clone()));
            } else if let Some(rel) = crate::notes::ui::add_note(st, folder.as_deref(), title) {
                st.toast_ok(format!("Created \u{201c}{}\u{201d}", ellipsize(&st.notes.label(&rel), 40)));
            }
        }
        Make::List(name) => {
            let id = st.store.add_list(name, context_folder(st));
            go_tasks(st, Selection::List(id));
            st.focus_quick_add = true;
        }
        Make::Folder(name) => {
            let id = st.store.add_folder(name);
            go_tasks(st, Selection::Folder(id));
        }
        Make::Notebook(name) => match st.notes.create_folder("", name, Some(crate::notes::order::FolderKind::Notebook)) {
            Ok(rel) => {
                st.section = Section::Notes;
                st.notes_ui.request_home = Some(rel);
            }
            Err(e) => st.toast_err(format!("Could not create the notebook: {e}")),
        },
    }
}

// ---------------------------------------------------------------------------
// Opening things
// ---------------------------------------------------------------------------


pub(crate) fn go_tasks(st: &mut AppState, sel: Selection) {
    st.section = Section::Tasks;
    st.selection = sel;
    st.filter.clear();
}

/// Open a task: switch to its list unless the current view already includes
/// it, clear the filter and show its details.
pub(crate) fn open_task(st: &mut AppState, id: Id) {
    let Some(t) = st.store.task(id) else {
        st.toast_err("That task no longer exists");
        return;
    };
    let list = t.list;
    let visible = st.in_selection(t);
    st.section = Section::Tasks;
    if !visible {
        st.selection = Selection::List(list);
    }
    st.filter.clear();
    // The detail panel is hidden in focus mode; the user asked to see the task.
    st.focus_mode = false;
    st.select_task(id);
}

/// Show an event's next occurrence, and its details.
pub(crate) fn open_event(st: &mut AppState, id: Id) {
    open_event_at(st, id, None);
}

/// Show the event on the day `at`, or on its next one.
fn open_event_at(st: &mut AppState, id: Id, at: Option<NaiveDateTime>) {
    let Some(e) = st.events.event(id) else { return };
    let at = occurrence(e, at, st.now);
    if let Some(c) = st.events.calendar_mut(e.calendar) {
        c.visible = true;
    }
    st.section = Section::Calendar;
    st.focus_mode = false;
    st.cal.jump_to = Some(at.date());
    st.select_event(id, Some(at));
}
pub(super) fn run_command(st: &mut AppState, c: Cmd) {
    match c {
        Cmd::Go(s) => go_tasks(st, Selection::Smart(s)),
        Cmd::View(v) => {
            st.section = Section::Tasks;
            st.set_view(v);
        }
        Cmd::NewTask => {
            st.section = Section::Tasks;
            st.focus_quick_add = true;
        }
        Cmd::NewNote => {
            st.section = Section::Notes;
            st.notes_ui.request_new = Some(NewItem::Note(note_folder(st)));
        }
        Cmd::Daily | Cmd::Template(_) => {
            st.section = Section::Notes;
            st.notes_ui.request_new = Some(match c {
                Cmd::Template(t) => NewItem::Template(t),
                _ => NewItem::Daily,
            });
        }
        Cmd::NewFile | Cmd::OpenFile => {
            use crate::notes::ui::FileDialog;
            st.section = Section::Notes;
            st.notes_ui.request_file = Some(if c == Cmd::NewFile { FileDialog::New } else { FileDialog::Open });
        }
        Cmd::NewList => {
            st.name_dialog = Some((NameDialog::NewList { folder: context_folder(st) }, String::new()));
        }
        Cmd::NewFolder => st.name_dialog = Some((NameDialog::NewFolder, String::new())),
        Cmd::NewTaskFolder => {
            if let Some(list) = st.selection.within_list() {
                st.name_dialog = Some((NameDialog::NewTaskFolder { list, task: None }, String::new()));
            }
        }
        Cmd::ToggleCompleted => {
            st.set_show_completed(!st.show_completed_setting());
            st.toast(if st.show_completed_setting() { "Showing completed tasks" } else { "Hiding completed tasks" });
        }
        Cmd::Theme(t) => {
            if st.settings.theme != t {
                st.settings.theme = t;
                st.settings_dirty = true;
            }
        }
        Cmd::Sort(s) => {
            st.section = Section::Tasks;
            st.set_sort(s);
        }
        Cmd::FocusMode => st.focus_mode = !st.focus_mode,
        Cmd::SplitScreen => st.split.ask(Request::Toggle),
        Cmd::SwitchPane => st.split.ask(Request::Switch),
        Cmd::SwapPanes => st.split.ask(Request::SwapSides),
        Cmd::StartFocus => match st.selected_task.filter(|id| st.store.task(*id).is_some()) {
            Some(id) => pomodoro::start_for_task(st, id),
            None => pomodoro::start(st, None),
        },
        Cmd::PauseFocus => pomodoro::pause(st),
        Cmd::ResumeFocus => pomodoro::resume(st),
        Cmd::SkipFocus => pomodoro::skip(st),
        Cmd::StopFocus => pomodoro::stop(st),
        Cmd::BarSettings => settings_ui::open_tab(st, SettingsTab::CommandBar),
        // Shown in the bar itself (`activate`).
        Cmd::Help => {}
        Cmd::Settings => st.show_settings = true,
        Cmd::Shortcuts => settings_ui::open_tab(st, SettingsTab::Shortcuts),
        Cmd::Customize => settings_ui::open_tab(st, SettingsTab::Layout),
        Cmd::CheckUpdates => {
            settings_ui::open_tab(st, SettingsTab::Updates);
            st.updater.check(false);
        }
        Cmd::SaveNow => {
            if st.save_all() {
                st.toast_ok("Saved");
            }
        }
        Cmd::GoTasks => st.section = Section::Tasks,
        Cmd::GoNotes => st.section = Section::Notes,
        Cmd::TasksHome => st.go_task_home(),
        Cmd::CalendarHome => {
            st.section = Section::Calendar;
            crate::views::calendar::planner::set_home(st, true);
        }
        Cmd::NotesHome => {
            st.section = Section::Notes;
            st.notes_ui.request_home = Some(String::new());
        }
        Cmd::Graph => {
            st.section = Section::Notes;
            st.notes_ui.request_graph = true;
        }
        Cmd::Trash => crate::trash::dialog::open(st),
        Cmd::GoCalendar => st.section = Section::Calendar,
        Cmd::NewEvent => {
            st.section = Section::Calendar;
            st.cal.request_new_event = true;
        }
        Cmd::ImportCalendar => {
            st.section = Section::Calendar;
            st.cal.request_import = true;
        }
        Cmd::SubscribeCalendar => {
            st.section = Section::Calendar;
            crate::views::calendar::planner::open_subscribe(st);
        }
        Cmd::ExportCalendar => {
            st.section = Section::Calendar;
            crate::views::calendar::planner::open_export(st);
        }
        Cmd::NoteHistory => {
            st.section = Section::Notes;
            st.notes_ui.request_history = true;
        }
        Cmd::PrintNote => {
            st.section = Section::Notes;
            crate::notes::print::request(st);
        }
        Cmd::InsertDrawing => {
            st.section = Section::Notes;
            st.notes_ui.request_drawing = true;
        }
        Cmd::PinNote => crate::notes::ui::starred::toggle_open_pin(st),
        Cmd::StarNote => crate::notes::ui::starred::toggle_open_star(st),
        Cmd::ReloadNotes => {
            st.notes.scan();
            let n = st.notes.notes().count();
            st.toast(format!("Notes reloaded ({n} note{})", if n == 1 { "" } else { "s" }));
        }
    }
}


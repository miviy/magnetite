//! The task being typed in the add-task box, shown in the details panel
//! before it is added (`views::detail::show_new`).
//!
//! The text and the panel both describe the task. `typed` is what the text
//! alone would make; `task` is what gets added. A detail that differs between
//! them was set by hand, and further typing leaves it alone.

use std::ops::Range;

use eframe::egui;

use super::{build, insert, resolve_reminder, Detail, Parsed};
use crate::model::{tag_eq, Id, Task, TaskPlace};
use crate::state::{AppState, Section};
use crate::views::detail;

/// The id of a task that hasn't been added (`TaskStore` ids start at 1).
pub const DRAFT_ID: Id = 0;

#[derive(Clone, Debug)]
pub struct NewTask {
    typed: Task,
    pub task: Task,
    /// The panel was closed for this task; the next one opens it again.
    pub closed: bool,
    /// Add the task (asked for in the panel).
    pub add: bool,
}

fn has_tag(tags: &[String], tag: &str) -> bool {
    tags.iter().any(|t| tag_eq(t, tag))
}

/// Point the sources of tags in `from` at the same tags in `to`. Tags that
/// aren't there lose theirs.
fn point_at_tags(sources: &mut Vec<(Detail, Range<usize>)>, from: &[String], to: &[String]) {
    sources.retain_mut(|(detail, _)| {
        let Detail::Tag(i) = detail else { return true };
        let at = from.get(*i).and_then(|tag| to.iter().position(|t| tag_eq(t, tag)));
        *i = at.unwrap_or(*i);
        at.is_some()
    });
}

/// Follow the text for a detail that wasn't set by hand.
fn follow<T: Clone + PartialEq>(mine: &mut T, was: &mut T, now: T) {
    if *mine == *was {
        mine.clone_from(&now);
    }
    *was = now;
}

impl NewTask {
    fn new(typed: Task) -> Self {
        Self { task: typed.clone(), typed, closed: false, add: false }
    }

    /// Take in what the text says now. Details that only the panel sets
    /// (notes, subtasks, urgency…) are never in the text and need nothing here.
    fn update(&mut self, st: &AppState, parsed: &Parsed) {
        let now = build(st, parsed);
        let (mine, was) = (&mut self.task, &mut self.typed);
        // Tags are a set: keep the ones added by hand and leave out the ones removed.
        let mut tags: Vec<String> = now.tags.iter().filter(|t| !has_tag(&was.tags, t) || has_tag(&mine.tags, t)).cloned().collect();
        tags.extend(mine.tags.iter().filter(|t| !has_tag(&was.tags, t) && !has_tag(&now.tags, t)).cloned());
        mine.tags = tags;
        was.tags = now.tags;
        follow(&mut mine.title, &mut was.title, now.title);
        // A folder is one of its list's, so the two go together.
        if mine.place() == was.place() {
            (mine.list, mine.folder) = (now.list, now.folder);
        }
        (was.list, was.folder) = (now.list, now.folder);
        follow(&mut mine.due, &mut was.due, now.due);
        follow(&mut mine.due_time, &mut was.due_time, now.due_time);
        follow(&mut mine.start, &mut was.start, now.start);
        follow(&mut mine.priority, &mut was.priority, now.priority);
        follow(&mut mine.important, &mut was.important, now.important);
        follow(&mut mine.recurrence, &mut was.recurrence, now.recurrence);
        follow(&mut mine.estimate_min, &mut was.estimate_min, now.estimate_min);
        if mine.due.is_none() {
            mine.due_time = None;
        }
        // The reminder counts back from the due date the task will have.
        let reminder = if mine.due == was.due {
            resolve_reminder(st, parsed, mine.due, mine.due_time)
        } else if mine.due.is_none() && parsed.reminder.is_none() {
            None // nothing left to count back from
        } else {
            resolve_reminder(st, &Parsed { due: mine.due, ..parsed.clone() }, mine.due, mine.due_time)
        };
        if mine.no_reminder {
            was.reminder = reminder; // "No reminder" was picked by hand
        } else {
            follow(&mut mine.reminder, &mut was.reminder, reminder);
        }
    }

    /// Take in what the panel changed. Moving the due date moves the reminder
    /// with it, which doesn't make it a reminder set by hand.
    pub fn edit(&mut self, mut edited: Task) {
        let due_changed = (edited.due, edited.due_time) != (self.task.due, self.task.due_time);
        if due_changed && self.task.reminder == self.typed.reminder {
            edited.reminder = self.task.reminder;
        }
        // Its place in the list is found when it is added.
        edited.order = self.typed.order;
        self.task = edited;
    }

    /// A tag was renamed or deleted (`None`) everywhere, so here too.
    pub fn replace_tag(&mut self, from: &str, to: Option<&str>) {
        let tags = &mut self.task.tags;
        let Some(at) = tags.iter().position(|t| tag_eq(t, from)) else { return };
        tags.retain(|t| !tag_eq(t, from));
        if let Some(to) = to.filter(|to| !has_tag(tags, to)) {
            tags.insert(at.min(tags.len()), to.to_owned());
        }
    }

    /// Something was set in the panel.
    fn by_hand(&self) -> bool {
        self.task != self.typed
    }

    /// `detail` was set in the panel, whatever the text says. Tags aren't one
    /// detail but many: see `still_typed`.
    pub(super) fn set_by_hand(&self, detail: Detail) -> bool {
        let (mine, was) = (&self.task, &self.typed);
        let due_changed = (mine.due, mine.due_time) != (was.due, was.due_time);
        match detail {
            Detail::List => mine.place() != was.place(),
            Detail::Due => mine.due != was.due,
            Detail::Time => mine.due_time != was.due_time,
            Detail::Start => mine.start != was.start,
            Detail::Priority => mine.priority != was.priority,
            Detail::Important => mine.important != was.important,
            Detail::Repeat => mine.recurrence != was.recurrence,
            Detail::Estimate => mine.estimate_min != was.estimate_min,
            Detail::Reminder => due_changed || mine.no_reminder || mine.reminder != was.reminder,
            Detail::Tag(_) => false,
        }
    }

    /// `parsed` without the details that were replaced by hand, so the chips
    /// under the box show only words that still count.
    fn still_typed(&self, parsed: &Parsed) -> Parsed {
        let mine = &self.task;
        let replaced = |detail: Detail| match detail {
            Detail::Tag(i) => !parsed.tags.get(i).is_some_and(|tag| has_tag(&mine.tags, tag)),
            detail => self.set_by_hand(detail),
        };
        let mut p = parsed.clone();
        p.tags.retain(|tag| has_tag(&mine.tags, tag));
        p.sources = parsed.sources.iter().filter(|s| !replaced(s.0)).cloned().collect();
        point_at_tags(&mut p.sources, &parsed.tags, &p.tags);
        if replaced(Detail::List) {
            p.list = None;
        }
        if replaced(Detail::Due) {
            p.due = None;
        }
        if replaced(Detail::Time) {
            p.due_time = None;
        }
        if replaced(Detail::Start) {
            p.start = None;
        }
        if replaced(Detail::Priority) {
            p.priority = None;
        }
        if replaced(Detail::Important) {
            p.important = false;
        }
        if replaced(Detail::Repeat) {
            p.recurrence = None;
        }
        if replaced(Detail::Estimate) {
            p.estimate_min = None;
        }
        if replaced(Detail::Reminder) {
            p.reminder = None;
            p.reminder_offset_min = None;
        }
        p
    }

    /// Everything the task has, in the form the chips read.
    fn whole(&self, parsed: &Parsed) -> Parsed {
        let t = &self.task;
        let typed = self.still_typed(parsed);
        let mut sources = typed.sources;
        point_at_tags(&mut sources, &typed.tags, &t.tags);
        Parsed {
            title: t.title.clone(),
            due: t.due,
            due_time: t.due_time,
            start: t.start,
            reminder: t.reminder,
            reminder_offset_min: None,
            priority: Some(t.priority),
            important: t.important,
            tags: t.tags.clone(),
            list: typed.list,
            recurrence: t.recurrence,
            estimate_min: t.estimate_min,
            sources,
            ..Default::default()
        }
    }
}

/// The details panel shows the task being typed.
pub fn shown(st: &AppState) -> bool {
    st.details_fit
        && st.section == Section::Tasks
        && st.selected_task.is_none()
        && st.new_task.as_ref().is_some_and(|new| !new.closed)
}

/// Keep the draft in step with the text. Without text (`None`) it goes away,
/// unless something was set by hand: that waits for the text to come back.
pub fn sync(ctx: &egui::Context, st: &mut AppState, parsed: Option<&Parsed>) {
    let blank = Parsed::default();
    let waits = st.new_task.as_ref().is_some_and(|new| new.by_hand() && !new.closed);
    let parsed = parsed.or(waits.then_some(&blank));
    let Some(parsed) = parsed.filter(|_| st.settings.new_task_details) else {
        if st.new_task.take().is_some() {
            ctx.request_repaint();
        }
        return;
    };
    let changed = match st.new_task.take() {
        Some(mut new) => {
            let before = new.task.clone();
            new.update(st, parsed);
            let changed = new.task != before;
            st.new_task = Some(new);
            changed
        }
        None => {
            detail::forget_new(ctx);
            st.new_task = Some(Box::new(NewTask::new(build(st, parsed))));
            true
        }
    };
    // The panel is drawn before the box, so it catches up in the next frame.
    if changed {
        ctx.request_repaint();
    }
}

/// Add the task the text and the panel describe, and keep its details open.
pub(super) fn add(ctx: &egui::Context, st: &mut AppState, parsed: &Parsed) -> Id {
    sync(ctx, st, Some(parsed));
    let Some(new) = st.new_task.take() else {
        return super::apply(st, parsed.clone());
    };
    let mut task = new.task.clone();
    task.created = st.now;
    let id = insert(st, task, &new.still_typed(parsed));
    if !new.closed {
        detail::adopt_new(ctx, id);
        st.show_new_task(id);
    }
    id
}

/// Magnetite is closing: add a task with details set by hand rather than lose
/// them. Text alone is dropped, as when there is no details panel.
pub fn keep(st: &mut AppState) {
    if let Some(new) = st.new_task.take_if(|new| new.by_hand()) {
        let mut task = new.task;
        task.created = st.now;
        insert(st, task, &Parsed::default());
        st.quick_add_text.clear();
    }
}

/// What the chips under the box describe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Chips {
    /// The text and what the view adds to it.
    Text,
    /// Only the words that count: the panel shows the whole task.
    Words,
    /// The whole task, which goes to this list or folder. Some of it was set by hand
    /// in a panel that isn't open now.
    Task(TaskPlace),
}

/// What the chips under the box should show, or `None` for `parsed` as it is.
pub(super) fn chips(st: &AppState, parsed: &Parsed) -> (Chips, Option<Parsed>) {
    match &st.new_task {
        Some(new) if shown(st) => (Chips::Words, Some(new.still_typed(parsed))),
        Some(new) if new.by_hand() => (Chips::Task(new.task.place()), Some(new.whole(parsed))),
        _ => (Chips::Text, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Priority, ReminderChoice, Status, Subtask};
    use crate::quickadd::parse;
    use chrono::{NaiveDate, NaiveDateTime, NaiveTime};

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, day).unwrap()
    }

    /// Friday noon, in the All tasks list.
    fn now() -> NaiveDateTime {
        d(20).and_hms_opt(12, 0, 0).unwrap()
    }

    struct Entry {
        ctx: egui::Context,
        st: AppState,
        dir: std::path::PathBuf,
    }

    impl Entry {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("magnetite-draft-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let mut st = AppState::new(crate::storage::Storage::new(dir.clone()));
            st.now = now();
            st.today = now().date();
            st.selection = crate::state::Selection::Smart(crate::state::Smart::All);
            st.details_fit = true;
            Self { ctx: egui::Context::default(), st, dir }
        }

        fn parsed(&self, text: &str) -> Parsed {
            parse(text, self.st.now, true)
        }

        fn typed(&mut self, text: &str) -> &Task {
            let p = self.parsed(text);
            sync(&self.ctx, &mut self.st, Some(&p));
            &self.st.new_task.as_ref().unwrap().task
        }

        /// Change the draft as the panel does.
        fn by_hand(&mut self, change: impl FnOnce(&mut Task)) {
            let new = self.st.new_task.as_mut().unwrap();
            let mut t = new.task.clone();
            change(&mut t);
            new.edit(t);
        }

        fn add(&mut self, text: &str) -> Task {
            let p = self.parsed(text);
            let id = add(&self.ctx, &mut self.st, &p);
            self.st.store.task(id).unwrap().clone()
        }
    }

    impl Drop for Entry {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn details_set_by_hand_survive_more_typing() {
        let mut b = Entry::new("hand");
        b.typed("Essay tomorrow #english");
        b.by_hand(|t| {
            t.due = Some(d(28));
            t.priority = Priority::High;
            t.urgent = Some(true);
            t.notes = "two pages".into();
            t.subtasks.push(Subtask { title: "outline".into(), done: false });
            t.tags.push("school".into());
        });
        let t = b.typed("Essay draft tomorrow 5pm !low #english #draft ~45m");
        assert_eq!(t.title, "Essay draft");
        assert_eq!((t.due, t.due_time), (Some(d(28)), NaiveTime::from_hms_opt(17, 0, 0)));
        assert_eq!((t.priority, t.urgent, t.estimate_min), (Priority::High, Some(true), Some(45)));
        assert_eq!(t.tags, ["english", "draft", "school"]);

        // A tag taken off by hand stays off, and words taken back take their detail with them.
        b.by_hand(|t| t.tags.retain(|tag| tag != "english"));
        let t = b.typed("Essay draft #english");
        assert_eq!(t.tags, ["school"]);
        assert_eq!((t.due, t.due_time, t.estimate_min), (Some(d(28)), None, None));

        let t = b.add("Essay draft #english");
        assert_eq!((t.title.as_str(), t.due, t.notes.as_str(), t.subtasks.len()), ("Essay draft", Some(d(28)), "two pages", 1));
        assert_ne!(t.id, DRAFT_ID);
        assert_eq!(b.st.selected_task, Some(t.id), "its details stay open");
        assert!(b.st.new_task.is_none());
        // The next task starts clean.
        let t = b.typed("Buy milk");
        assert_eq!((t.priority, t.due, t.notes.as_str(), t.tags.len()), (Priority::None, None, "", 0));
    }

    #[test]
    fn the_reminder_follows_the_due_date_the_task_gets() {
        let mut b = Entry::new("reminder");
        assert_eq!(b.typed("Quiz tomorrow 3pm remind 30m").reminder, d(21).and_hms_opt(14, 30, 0));
        // The panel's date picker moves the reminder along; it is still the typed one.
        b.by_hand(|t| {
            crate::views::calendar::change_due(t, d(25));
        });
        assert_eq!(b.typed("Quiz tomorrow 3pm remind 30m").reminder, d(25).and_hms_opt(14, 30, 0));
        assert_eq!(b.typed("Quiz tomorrow 6pm remind 30m").reminder, d(25).and_hms_opt(17, 30, 0));
        assert_eq!(b.typed("Quiz tomorrow 6pm remind 1h").reminder, d(25).and_hms_opt(17, 0, 0));
        // One set by hand stays where it was put.
        b.by_hand(|t| t.reminder = d(24).and_hms_opt(8, 0, 0));
        assert_eq!(b.add("Quiz tomorrow 7pm").reminder, d(24).and_hms_opt(8, 0, 0));
        // No date, no time and no reminder left over.
        b.typed("Quiz tomorrow 3pm");
        b.by_hand(|t| (t.due, t.due_time) = (None, None));
        let t = b.add("Quiz tomorrow 3pm");
        assert_eq!((t.due, t.due_time, t.reminder), (None, None, None));
        // Neither typing nor the automatic reminder undoes "No reminder".
        b.typed("Quiz tomorrow 3pm");
        b.by_hand(|t| t.set_reminder(ReminderChoice::Never));
        let text = "Quiz tomorrow 3pm remind 1h";
        assert_eq!(b.typed(text).reminder, None);
        assert_eq!(chips(&b.st, &b.parsed(text)).1.unwrap().reminder_offset_min, None);
        let id = b.add(text).id;
        crate::reminders::tick(&mut b.st);
        let t = b.st.store.task(id).unwrap();
        assert_eq!((t.reminder, t.reminder_choice()), (None, ReminderChoice::Never));
    }

    #[test]
    fn a_list_and_its_folder_go_together() {
        let mut b = Entry::new("folder");
        let calc = b.st.store.add_list("Calc", None);
        let tests = b.st.store.add_task_folder(calc, "Tests").unwrap();
        let other = b.st.store.add_list("Other", None);
        let in_tests = TaskPlace { list: calc, folder: Some(tests) };
        assert_eq!(b.typed("Quiz @calc/tests").place(), in_tests);
        // Another list picked by hand doesn't keep the typed list's folder.
        b.by_hand(|t| (t.list, t.folder, t.order) = (other, None, 7));
        assert_eq!(b.typed("Quiz 2 @calc/tests").place(), TaskPlace::list(other));
        // Put back, it follows the text again and nothing counts as set by hand.
        b.by_hand(|t| (t.list, t.folder, t.order) = (calc, Some(tests), 9));
        assert!(!b.st.new_task.as_ref().unwrap().by_hand());
        assert_eq!(b.typed("Quiz 2 @other").place(), TaskPlace::list(other));
        // Taken out of the folder by hand.
        b.typed("Quiz 2 @calc/tests");
        b.by_hand(|t| t.folder = None);
        assert_eq!(b.add("Quiz 2 @calc/tests").place(), TaskPlace::list(calc));
    }

    #[test]
    fn chips_show_only_words_that_count() {
        let mut b = Entry::new("chips");
        let text = "Essay tomorrow !low #english @nowhere";
        b.typed(text);
        let p = b.parsed(text);
        assert_eq!(chips(&b.st, &p), (Chips::Words, Some(p.clone())));
        let other = b.st.store.add_list("Other", None);
        b.by_hand(|t| {
            t.due = Some(d(28));
            t.tags.clear();
            t.list = other;
        });
        let shown = chips(&b.st, &p).1.unwrap();
        assert_eq!((shown.due, shown.priority, shown.tags.len(), shown.list), (None, Some(Priority::Low), 0, None));
        // A list picked by hand settles the one that wasn't found.
        b.st.toasts.clear();
        let t = b.add(text);
        assert_eq!(t.list, other);
        assert!(b.st.toasts.iter().all(|t| !t.text.contains("No list matches")));
    }

    #[test]
    fn a_task_can_start_completed_or_in_progress() {
        let mut b = Entry::new("status");
        b.typed("Read");
        b.by_hand(|t| t.status = Status::Done);
        let t = b.add("Read");
        assert!(t.is_done() && t.completed.is_some());
        b.typed("Write");
        b.by_hand(|t| t.status = Status::Doing);
        assert_eq!(b.add("Write").status, Status::Doing);
    }

    #[test]
    fn nothing_opens_when_closed_turned_off_or_too_narrow() {
        let mut b = Entry::new("off");
        // Closed for this task: what was set by hand still counts.
        b.typed("One");
        assert!(shown(&b.st));
        b.by_hand(|t| t.priority = Priority::High);
        b.st.new_task.as_mut().unwrap().closed = true;
        assert!(!shown(&b.st));
        assert_eq!(b.add("One").priority, Priority::High);
        assert_eq!(b.st.selected_task, None);
        // The next one opens again, except on a narrow window.
        b.typed("Two");
        assert!(shown(&b.st));
        b.st.details_fit = false;
        assert!(!shown(&b.st));
        b.add("Two");
        assert_eq!(b.st.selected_task, None);
        // Turned off in Settings.
        b.st.details_fit = true;
        b.st.settings.new_task_details = false;
        let p = b.parsed("Three !high");
        sync(&b.ctx, &mut b.st, Some(&p));
        assert!(b.st.new_task.is_none());
        assert_eq!(b.add("Three !high").priority, Priority::High);
        assert_eq!(b.st.selected_task, None);
    }

    #[test]
    fn emptying_the_box_keeps_details_set_by_hand() {
        let mut b = Entry::new("blank");
        // Nothing set by hand: the draft goes with the text.
        b.typed("Essay tomorrow");
        sync(&b.ctx, &mut b.st, None);
        assert!(b.st.new_task.is_none());

        b.typed("Essay tomorrow #english");
        b.by_hand(|t| t.notes = "two pages".into());
        sync(&b.ctx, &mut b.st, None);
        let t = &b.st.new_task.as_ref().unwrap().task;
        assert_eq!((t.due, t.tags.len(), t.notes.as_str()), (None, 0, "two pages"), "what the text said goes with it");
        assert!(shown(&b.st));
        let t = b.add("Report");
        assert_eq!((t.title.as_str(), t.notes.as_str()), ("Report", "two pages"));

        // Closing the panel then lets go of it.
        b.st.selected_task = None;
        b.typed("Essay");
        b.by_hand(|t| t.priority = Priority::High);
        b.st.new_task.as_mut().unwrap().closed = true;
        sync(&b.ctx, &mut b.st, None);
        assert!(b.st.new_task.is_none());
    }

    #[test]
    fn closing_the_app_adds_a_task_with_details_set_by_hand() {
        let mut b = Entry::new("quit");
        b.st.quick_add_text = "Essay".into();
        b.typed("Essay");
        keep(&mut b.st);
        assert!(b.st.store.tasks.is_empty(), "text alone is dropped");
        b.by_hand(|t| t.notes = "two pages".into());
        keep(&mut b.st);
        keep(&mut b.st);
        let tasks = &b.st.store.tasks;
        assert_eq!((tasks.len(), tasks[0].title.as_str(), tasks[0].notes.as_str()), (1, "Essay", "two pages"));
        assert!(b.st.quick_add_text.is_empty());
    }

    #[test]
    fn chips_show_the_whole_task_when_its_panel_is_closed() {
        let mut b = Entry::new("whole");
        b.st.selection = crate::state::Selection::Smart(crate::state::Smart::Today);
        let p = b.parsed("Essay !low");
        b.typed("Essay !low");
        b.st.new_task.as_mut().unwrap().closed = true;
        assert_eq!(chips(&b.st, &p), (Chips::Text, None));
        // Taking off the date the Today view gave is not undone by the chips.
        let other = b.st.store.add_list("Other", None);
        b.by_hand(|t| {
            t.due = None;
            t.list = other;
            t.priority = Priority::High;
        });
        let (kind, whole) = chips(&b.st, &p);
        let whole = whole.unwrap();
        assert_eq!(kind, Chips::Task(TaskPlace::list(other)));
        assert_eq!((whole.title.as_str(), whole.due, whole.priority), ("Essay", None, Some(Priority::High)));
    }

    #[test]
    fn tags_that_differ_only_in_case_are_one_tag() {
        let mut b = Entry::new("tagcase");
        b.typed("Essay");
        b.by_hand(|t| t.tags.push("School".into()));
        assert_eq!(b.typed("Essay #school").tags, ["school"]);
        let p = b.parsed("Essay #SCHOOL");
        b.typed("Essay #SCHOOL");
        assert_eq!(chips(&b.st, &p).1.unwrap().tags, ["SCHOOL"]);
    }

    #[test]
    fn a_chips_words_can_go_back_to_the_title() {
        let mut b = Entry::new("undo");
        let text = "Essay !low #english #draft ~45m";
        b.typed(text);
        let p = b.parsed(text);
        let words = |p: &Parsed, d| p.words_for(d).into_iter().map(|r| &text[r]).collect::<Vec<_>>();
        b.by_hand(|t| {
            t.priority = Priority::High;
            t.tags = vec!["school".into(), "draft".into()];
        });
        // Only words that still count, and each tag at its own words.
        let shown = chips(&b.st, &p).1.unwrap();
        assert_eq!((shown.tags.len(), words(&shown, Detail::Tag(0))), (1, vec!["#draft"]));
        assert_eq!((words(&shown, Detail::Priority).len(), words(&shown, Detail::Estimate)), (0, vec!["~45m"]));
        b.st.new_task.as_mut().unwrap().closed = true;
        let whole = chips(&b.st, &p).1.unwrap();
        assert_eq!((whole.tags.len(), words(&whole, Detail::Tag(0)).len()), (2, 0));
        assert_eq!(words(&whole, Detail::Tag(1)), ["#draft"]);
    }

    #[test]
    fn a_tag_renamed_or_deleted_everywhere_follows_in_the_draft() {
        let mut b = Entry::new("tagrename");
        let id = b.st.store.add_task(b.st.store.inbox_id(), "Old");
        b.st.store.task_mut(id).unwrap().tags = vec!["school".into()];
        b.typed("Essay #math");
        b.by_hand(|t| t.tags.extend(["school".into(), "new".into()]));
        crate::views::tags::rename(&mut b.st, "school", "uni");
        // On no other task yet.
        crate::views::tags::rename(&mut b.st, "new", "fresh");
        assert_eq!(b.typed("Essay #math").tags, ["math", "uni", "fresh"]);
        crate::views::tags::delete(&mut b.st, "uni");
        crate::views::tags::delete(&mut b.st, "math");
        assert_eq!(b.add("Essay #math").tags, ["fresh"]);
    }

    #[test]
    fn a_reminder_counting_back_goes_with_the_due_date() {
        let mut b = Entry::new("noreminder");
        b.typed("Quiz tomorrow 3pm remind 1h");
        b.by_hand(|t| t.due = None);
        assert_eq!(b.typed("Quiz tomorrow 3pm remind 1h").reminder, None);
        // One with its own time doesn't need the date.
        let at = b.parsed("Quiz tomorrow 3pm remind at 4pm").reminder;
        assert!(at.is_some());
        assert_eq!(b.typed("Quiz tomorrow 3pm remind at 4pm").reminder, at);
    }
}

//! Core data model for tasks, lists and folders.
//!
//! Everything lives in a few flat `Vec`s. Linear scans over a few thousand
//! small structs are faster and far leaner than maps of boxed nodes, and the
//! whole store serialises to a single compact JSON file.

use chrono::{Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};

use crate::notes::bullets::{Bullets, ListLook};
use crate::notes::page;

pub type Id = u64;

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

/// How a task's reminder is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReminderChoice {
    /// As Settings > Notifications says, following the due date.
    Automatic,
    Never,
    /// Its own moment.
    At(NaiveDateTime),
}

/// Kanban column / workflow state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Status {
    #[default]
    Todo,
    Doing,
    Waiting,
    Done,
}

impl Status {
    pub const ALL: [Status; 4] = [Status::Todo, Status::Doing, Status::Waiting, Status::Done];
    pub fn label(self) -> &'static str {
        match self {
            Status::Todo => "To do",
            Status::Doing => "In progress",
            Status::Waiting => "Waiting",
            Status::Done => "Done",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
pub enum Priority {
    #[default]
    None,
    Low,
    Medium,
    High,
}

impl Priority {
    pub const ALL: [Priority; 4] = [Priority::None, Priority::Low, Priority::Medium, Priority::High];
    pub fn label(self) -> &'static str {
        match self {
            Priority::None => "None",
            Priority::Low => "Low",
            Priority::Medium => "Medium",
            Priority::High => "High",
        }
    }
    /// Short marker used in compact rows ("!!!").
    pub fn bangs(self) -> &'static str {
        match self {
            Priority::None => "",
            Priority::Low => "!",
            Priority::Medium => "!!",
            Priority::High => "!!!",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RecurUnit {
    Day,
    Week,
    Month,
    Year,
}

/// Repetition rule. `weekdays` is a bitmask (bit 0 = Monday … bit 6 = Sunday)
/// used only with `RecurUnit::Week`; zero means "same weekday as the due date".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recurrence {
    pub every: u16,
    pub unit: RecurUnit,
    #[serde(default)]
    pub weekdays: u8,
    /// Schedule the next occurrence from the completion date instead of the
    /// due date ("every 3 days after I finish").
    #[serde(default)]
    pub from_completion: bool,
}

impl Recurrence {
    pub fn simple(every: u16, unit: RecurUnit) -> Self {
        Self { every: every.max(1), unit, weekdays: 0, from_completion: false }
    }

    pub fn describe(&self) -> String {
        let n = self.every.max(1);
        let unit = match self.unit {
            RecurUnit::Day => "day",
            RecurUnit::Week => "week",
            RecurUnit::Month => "month",
            RecurUnit::Year => "year",
        };
        let mut s = if n == 1 { format!("Every {unit}") } else { format!("Every {n} {unit}s") };
        if self.unit == RecurUnit::Week && self.weekdays != 0 {
            const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
            let days: Vec<&str> = (0..7).filter(|i| self.weekdays & (1 << i) != 0).map(|i| NAMES[i]).collect();
            s.push_str(" on ");
            s.push_str(&days.join(", "));
        }
        if self.from_completion {
            s.push_str(" (after completion)");
        }
        s
    }

    /// Next occurrence, saturating at the end of the calendar.
    pub fn next_after(&self, from: NaiveDate) -> NaiveDate {
        self.checked_next_after(from).unwrap_or(NaiveDate::MAX)
    }

    fn checked_next_after(&self, from: NaiveDate) -> Option<NaiveDate> {
        let n = self.every.max(1) as i64;
        let days = |offset| from.checked_add_signed(Duration::days(offset));
        match self.unit {
            RecurUnit::Day => days(n),
            RecurUnit::Week => {
                let mask = self.weekdays & 0x7f;
                if mask == 0 { return days(7 * n); }
                let weekday = from.weekday().num_days_from_monday();
                if let Some(next) = (weekday + 1..7).find(|day| mask & (1 << day) != 0) {
                    return days(i64::from(next - weekday));
                }
                days(7 * n - i64::from(weekday) + i64::from(mask.trailing_zeros()))
            }
            RecurUnit::Month => from.checked_add_months(chrono::Months::new(n as u32)),
            RecurUnit::Year => from.checked_add_months(chrono::Months::new(12 * n as u32)),
        }
    }

    /// First occurrence after the current one that is still due today or later.
    pub fn next_on_completion(&self, due: Option<NaiveDate>, today: NaiveDate) -> Option<NaiveDate> {
        let base = if self.from_completion { today } else { due.unwrap_or(today) };
        self.next_on_or_after(base, today)
    }

    /// First occurrence strictly after `base` that falls on or after `earliest`.
    pub fn next_on_or_after(&self, base: NaiveDate, earliest: NaiveDate) -> Option<NaiveDate> {
        let mut next = self.checked_next_after(base)?;
        if next >= earliest {
            return Some(next);
        }
        let interval = u32::from(self.every.max(1));
        match self.unit {
            RecurUnit::Day | RecurUnit::Week => {
                // A whole cycle preserves the weekday and the active week of a multi-week rule.
                let cycle = i64::from(interval) * if self.unit == RecurUnit::Week { 7 } else { 1 };
                let elapsed = (earliest - next).num_days();
                next += Duration::days(elapsed - elapsed % cycle);
            }
            RecurUnit::Month | RecurUnit::Year => {
                let months = interval * if self.unit == RecurUnit::Year { 12 } else { 1 };
                let elapsed = (earliest.year() - next.year()) * 12 + earliest.month0() as i32 - next.month0() as i32;
                let mut cycles = elapsed as u32 / months;
                // Preserve month-end clamping along the way. After a 400-year Gregorian
                // cycle, every possible month length in this schedule has been visited.
                for _ in 0..cycles.min(4800) {
                    if next.day() <= 28 { break; }
                    next = self.checked_next_after(next)?;
                    cycles -= 1;
                }
                next = next.checked_add_months(chrono::Months::new(cycles * months))?;
            }
        }
        while next < earliest {
            next = self.checked_next_after(next)?;
        }
        Some(next)
    }
}

/// Add calendar months, clamping the day (Jan 31 + 1 month = Feb 28/29).
pub fn add_months(d: NaiveDate, months: i32) -> NaiveDate {
    let span = chrono::Months::new(months.unsigned_abs());
    if months >= 0 {
        d.checked_add_months(span).unwrap_or(NaiveDate::MAX)
    } else {
        d.checked_sub_months(span).unwrap_or(NaiveDate::MIN)
    }
}

// ---------------------------------------------------------------------------
// Structs
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Subtask {
    pub title: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: Id,
    pub list: Id,
    /// The folder of its list the task is in ([`List::folders`]); `None` is
    /// loose in the list. Set it with the list: see [`TaskStore::move_task`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<Id>,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub priority: Priority,
    /// Eisenhower "important" flag.
    #[serde(default)]
    pub important: bool,
    /// Eisenhower urgency. `None` = automatic (urgent when due soon).
    #[serde(default)]
    pub urgent: Option<bool>,
    #[serde(default)]
    pub due: Option<NaiveDate>,
    #[serde(default)]
    pub due_time: Option<NaiveTime>,
    /// Hidden from Today/Upcoming until this date ("defer"/"snooze").
    #[serde(default)]
    pub start: Option<NaiveDate>,
    #[serde(default)]
    pub reminder: Option<NaiveDateTime>,
    /// One-off alert deadline. The base reminder remains anchored to the recurring schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<NaiveDateTime>,
    /// Set once the reminder notification was shown.
    #[serde(default)]
    pub reminder_fired: bool,
    /// Set when `reminder` is the automatic one (Settings > Notifications):
    /// the moment the settings asked for when it was worked out. While they
    /// still ask for the same moment, the reminder is left alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_reminder: Option<NaiveDateTime>,
    /// This task asked for no reminder, not even the automatic one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_reminder: bool,
    #[serde(default)]
    pub recurrence: Option<Recurrence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtasks: Vec<Subtask>,
    /// Estimated effort in minutes.
    #[serde(default)]
    pub estimate_min: Option<u32>,
    /// Focus (pomodoro) sessions spent on this task.
    #[serde(default)]
    pub pomodoros: u32,
    /// Path of a linked note, relative to the notes root.
    #[serde(default)]
    pub note: Option<String>,
    /// Manual ordering inside a list / column (lower first).
    #[serde(default)]
    pub order: i64,
    pub created: NaiveDateTime,
    #[serde(default)]
    pub completed: Option<NaiveDateTime>,
    /// Times this (recurring) task has been completed.
    #[serde(default)]
    pub completions: u32,
    /// Fingerprint of the archive record this task was restored from. It lets
    /// an interrupted restore finish its archive cleanup after later edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from: Option<u64>,
    /// A deliberate restore overrides automatic archiving for this completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_completed: Option<NaiveDateTime>,
}

impl Task {
    pub fn new(id: Id, list: Id, title: impl Into<String>) -> Self {
        Self {
            id,
            list,
            folder: None,
            title: title.into(),
            notes: String::new(),
            status: Status::Todo,
            priority: Priority::None,
            important: false,
            urgent: None,
            due: None,
            due_time: None,
            start: None,
            reminder: None,
            snoozed_until: None,
            reminder_fired: false,
            auto_reminder: None,
            no_reminder: false,
            recurrence: None,
            tags: Vec::new(),
            subtasks: Vec::new(),
            estimate_min: None,
            pomodoros: 0,
            note: None,
            order: 0,
            created: now(),
            completed: None,
            completions: 0,
            restored_from: None,
            keep_completed: None,
        }
    }

    /// Where the task is kept.
    pub fn place(&self) -> TaskPlace {
        TaskPlace { list: self.list, folder: self.folder }
    }

    #[inline]
    pub fn is_done(&self) -> bool {
        self.status == Status::Done
    }

    /// Where the task's reminder comes from.
    pub fn reminder_choice(&self) -> ReminderChoice {
        match self.reminder {
            Some(at) if self.auto_reminder.is_none() => ReminderChoice::At(at),
            _ if self.no_reminder => ReminderChoice::Never,
            _ => ReminderChoice::Automatic,
        }
    }

    /// Choose the task's reminder and arm it. `reminders::tick` works out
    /// when an automatic one is.
    pub fn set_reminder(&mut self, choice: ReminderChoice) {
        self.reminder = match choice {
            ReminderChoice::At(at) => Some(at),
            _ => None,
        };
        self.no_reminder = choice == ReminderChoice::Never;
        self.auto_reminder = None;
        self.snoozed_until = None;
        self.reminder_fired = false;
    }

    /// Due moment, using end of day when no time was given.
    pub fn due_datetime(&self) -> Option<NaiveDateTime> {
        self.due.map(|d| d.and_time(self.due_time.unwrap_or_else(|| NaiveTime::from_hms_opt(23, 59, 59).unwrap())))
    }

    pub fn is_overdue(&self, now: NaiveDateTime) -> bool {
        !self.is_done() && self.due_datetime().is_some_and(|d| d < now)
    }

    /// Effective urgency: explicit flag wins; otherwise urgent when due
    /// within `auto_days` days (or overdue).
    pub fn is_urgent(&self, today: NaiveDate, auto_days: u32) -> bool {
        match self.urgent {
            Some(u) => u,
            None => self.due.is_some_and(|d| (d - today).num_days() <= i64::from(auto_days)),
        }
    }

    /// Effective importance: explicit flag or high priority.
    pub fn is_important(&self) -> bool {
        self.important || self.priority == Priority::High
    }

    /// Hidden because its start date is in the future.
    pub fn is_deferred(&self, today: NaiveDate) -> bool {
        self.start.is_some_and(|s| s > today)
    }

    pub fn subtask_progress(&self) -> (usize, usize) {
        (self.subtasks.iter().filter(|s| s.done).count(), self.subtasks.len())
    }

    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| tag_eq(t, tag))
    }

    /// Case-insensitive match against title, notes and tags. `#name` also
    /// finds the tag as it is shown.
    /// `needle_lower` must already be lowercase.
    pub fn matches(&self, needle_lower: &str) -> bool {
        if needle_lower.is_empty() {
            return true;
        }
        if needle_lower.strip_prefix('#').is_some_and(|n| !n.is_empty() && self.tags.iter().any(|t| contains_ci(t, n))) {
            return true;
        }
        contains_ci(&self.title, needle_lower)
            || contains_ci(&self.notes, needle_lower)
            || self.tags.iter().any(|t| contains_ci(t, needle_lower))
            || self.subtasks.iter().any(|s| contains_ci(&s.title, needle_lower))
    }
}

/// Allocation-free-ish case-insensitive substring test (ASCII fast path).
pub fn contains_ci(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle_lower.is_ascii() {
        let h = hay.as_bytes();
        let n = needle_lower.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        return h.windows(n.len()).any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b));
    }
    hay.to_lowercase().contains(needle_lower)
}

/// Where an item that is moved goes among its new siblings (sidebar drag
/// and drop, Move up / Move down).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At<T> {
    Start,
    End,
    Before(T),
    After(T),
}

impl<T> At<T> {
    /// The same place, its anchor named another way.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> At<U> {
        match self {
            At::Start => At::Start,
            At::End => At::End,
            At::Before(a) => At::Before(f(a)),
            At::After(a) => At::After(f(a)),
        }
    }
}

impl At<String> {
    pub fn as_deref(&self) -> At<&str> {
        match self {
            At::Start => At::Start,
            At::End => At::End,
            At::Before(a) => At::Before(a),
            At::After(a) => At::After(a),
        }
    }
}

impl<T: PartialEq> At<T> {
    /// Put `item` in this place in `seq`, taking it out of where it was
    /// first. An anchor that isn't in `seq` (or is the item itself) counts
    /// as the end.
    pub fn insert(&self, seq: &mut Vec<T>, item: T) {
        seq.retain(|x| *x != item);
        let i = match self {
            At::Start => 0,
            At::End => seq.len(),
            At::Before(a) => seq.iter().position(|x| x == a).unwrap_or(seq.len()),
            At::After(a) => seq.iter().position(|x| x == a).map_or(seq.len(), |i| i + 1),
        };
        seq.insert(i, item);
    }

    /// The place one step up (`dir` < 0) or down from `item` in `seq`, if
    /// it isn't already first or last.
    pub fn step(seq: &[T], item: &T, dir: i32) -> Option<At<T>>
    where
        T: Clone,
    {
        let pos = seq.iter().position(|x| x == item)?;
        if dir < 0 {
            pos.checked_sub(1).map(|i| At::Before(seq[i].clone()))
        } else {
            seq.get(pos + 1).map(|next| At::After(next.clone()))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub order: i64,
}

/// A folder inside a list, such as Tests or Homework in a class's list. (A
/// [`Folder`] is the other way round: it holds lists.) Its id means something
/// only within its list, so a list archived and restored keeps its folders
/// whatever ids were given out since.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskFolder {
    pub id: Id,
    pub name: String,
}

/// Where a task is kept: a list and, unless it is loose in it, one of that
/// list's folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskPlace {
    pub list: Id,
    pub folder: Option<Id>,
}

impl TaskPlace {
    /// Loose in `list`.
    pub fn list(list: Id) -> Self {
        Self { list, folder: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct List {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<NaiveDateTime>,
    /// Older parents without a creation timestamp get an identity when
    /// archiving. Their creation day remains unknown for date filters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_identity: Option<i64>,
    pub id: Id,
    /// `None` = top level (not in a folder).
    #[serde(default)]
    pub folder: Option<Id>,
    pub name: String,
    /// Accent colour (sRGB).
    #[serde(default = "default_list_color")]
    pub color: [u8; 3],
    #[serde(default)]
    pub order: i64,
    /// Folders its tasks can be sorted into, in the order they are shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<TaskFolder>,
    /// Its folders are folded away in the sidebar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub folders_collapsed: bool,
    /// What this list shows its own way (its Settings, by right-clicking it).
    #[serde(default, skip_serializing_if = "ListOwn::is_empty", deserialize_with = "read_or_default")]
    pub own: ListOwn,
}

impl List {
    pub fn task_folder(&self, id: Id) -> Option<&TaskFolder> {
        self.folders.iter().find(|f| f.id == id)
    }
}

/// A list's own settings. What is `None` follows the app's settings. They are
/// part of the list, so they go wherever it does (renames, the archive).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListOwn {
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub view: Option<ViewMode>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub sort: Option<SortBy>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub show_completed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub compact_rows: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub sidebar_folders: Option<bool>,
}

impl ListOwn {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A choice this build can't read (a newer one, a hand-edited one) counts as
/// not made. It must not make the file it is in unreadable.
pub(crate) fn read_known<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(d: D) -> Result<Option<T>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

/// The app icon's id, or the default for a value of another kind.
fn read_icon<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(read_known(d)?.unwrap_or_else(|| crate::app_icon::DEFAULT.to_owned()))
}

/// [`read_known`], with the default in its place.
pub(crate) fn read_or_default<'de, D: serde::Deserializer<'de>, T: Default + serde::de::DeserializeOwned>(d: D) -> Result<T, D::Error> {
    Ok(read_known(d)?.unwrap_or_default())
}

pub fn default_list_color() -> [u8; 3] {
    [94, 129, 244]
}

/// Palette offered for lists and tags.
pub const LIST_COLORS: [[u8; 3]; 10] = [
    [94, 129, 244],
    [52, 168, 83],
    [234, 67, 53],
    [251, 188, 5],
    [171, 71, 188],
    [0, 172, 193],
    [255, 112, 67],
    [124, 179, 66],
    [236, 64, 122],
    [120, 144, 156],
];

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// How the Tasks section lays out its tasks. Saved by [`ViewMode::id`] in
/// `Settings::task_view`; `Settings::view` keeps a view that versions before
/// the Plan view can read (see `Settings::for_disk`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ViewMode {
    #[default]
    List,
    Kanban,
    Matrix,
    Calendar,
    /// The days you plan tasks on (`views::plan`).
    Plan,
}

impl ViewMode {
    pub const ALL: [ViewMode; 5] = [ViewMode::List, ViewMode::Kanban, ViewMode::Matrix, ViewMode::Calendar, ViewMode::Plan];
    pub fn label(self) -> &'static str {
        match self {
            ViewMode::List => "List",
            ViewMode::Kanban => "Board",
            ViewMode::Matrix => "Matrix",
            ViewMode::Calendar => "Calendar",
            ViewMode::Plan => "Plan",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            ViewMode::List => "list",
            ViewMode::Kanban => "board",
            ViewMode::Matrix => "matrix",
            ViewMode::Calendar => "calendar",
            ViewMode::Plan => "plan",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.id() == id)
    }

    /// `Settings::view` as written: only the views 0.6 and earlier know, so
    /// an older Magnetite can still read the file (it shows the List).
    fn serialize_known<S: serde::Serializer>(v: &ViewMode, s: S) -> Result<S::Ok, S::Error> {
        match v {
            ViewMode::Plan => ViewMode::List,
            v => *v,
        }
        .serialize(s)
    }

    /// `Settings::view` as read: a view this build doesn't know is the List.
    fn deserialize_known<'de, D: serde::Deserializer<'de>>(d: D) -> Result<ViewMode, D::Error> {
        #[derive(Deserialize)]
        enum Known {
            List,
            Kanban,
            Matrix,
            Calendar,
            Plan,
            #[serde(other)]
            Other,
        }
        Ok(match Known::deserialize(d)? {
            Known::List | Known::Other => ViewMode::List,
            Known::Kanban => ViewMode::Kanban,
            Known::Matrix => ViewMode::Matrix,
            Known::Calendar => ViewMode::Calendar,
            Known::Plan => ViewMode::Plan,
        })
    }
}

/// Layout of the Calendar section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum CalendarView {
    Day,
    #[default]
    Week,
    Month,
}

impl CalendarView {
    pub const ALL: [CalendarView; 3] = [CalendarView::Day, CalendarView::Week, CalendarView::Month];
    pub fn label(self) -> &'static str {
        match self {
            CalendarView::Day => "Day",
            CalendarView::Week => "Week",
            CalendarView::Month => "Month",
        }
    }
}

/// Where an image added to a note is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ImageStorage {
    /// A copy in a folder beside the note, named after it (`Lecture.assets/`).
    #[default]
    NoteFolder,
    /// A copy in one folder shared by every note (`image_folder`).
    SharedFolder,
    /// No copy: the note links to the image where it already is.
    LinkOriginal,
}

impl ImageStorage {
    pub const ALL: [ImageStorage; 3] = [ImageStorage::NoteFolder, ImageStorage::SharedFolder, ImageStorage::LinkOriginal];
    pub fn label(self) -> &'static str {
        match self {
            ImageStorage::NoteFolder => "A folder for each note",
            ImageStorage::SharedFolder => "One shared folder",
            ImageStorage::LinkOriginal => "Link to the original file",
        }
    }
}

/// How images show in a note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ImageDisplay {
    /// Always shown in the note, below their line.
    #[default]
    Inline,
    /// Shown as links; the picture appears while the pointer rests on one.
    OnHover,
    /// Shown as links only.
    Link,
}

impl ImageDisplay {
    pub const ALL: [ImageDisplay; 3] = [ImageDisplay::Inline, ImageDisplay::OnHover, ImageDisplay::Link];
    pub fn label(self) -> &'static str {
        match self {
            ImageDisplay::Inline => "Always",
            ImageDisplay::OnHover => "When pointing at the link",
            ImageDisplay::Link => "Never (links only)",
        }
    }
}

/// Where an image added to a note goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ImagePlace {
    #[default]
    OwnLine,
    /// At a side, with text beside it.
    Left,
    Right,
}

impl ImagePlace {
    pub const ALL: [ImagePlace; 3] = [ImagePlace::OwnLine, ImagePlace::Left, ImagePlace::Right];
    pub fn label(self) -> &'static str {
        match self {
            ImagePlace::OwnLine => "On their own line",
            ImagePlace::Left => "Left, with text beside them",
            ImagePlace::Right => "Right, with text beside them",
        }
    }
}

/// Size of note text, in points.
pub const NOTE_FONT_SIZE: std::ops::RangeInclusive<f32> = 8.0..=40.0;
/// Widest the text column of a note gets, in points.
pub const NOTE_WIDTH: std::ops::RangeInclusive<f32> = 300.0..=4000.0;

/// How far in the levels of a list can be set to be, in percent.
pub const LIST_INDENT_PCT: std::ops::RangeInclusive<u32> = 50..=250;
/// Image width as a share of the text column, in percent.
pub const IMAGE_WIDTH_PCT: std::ops::RangeInclusive<u8> = 10..=100;
/// Tallest an image is shown, in points.
pub const IMAGE_MAX_HEIGHT: std::ops::RangeInclusive<f32> = 60.0..=2000.0;
/// Default name of the shared attachments folder.
pub const DEFAULT_IMAGE_FOLDER: &str = "Attachments";

/// Hour heights offered for the Day and Week grids.
pub const CALENDAR_HOUR_HEIGHT: std::ops::RangeInclusive<f32> = 28.0..=120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
    System,
}

/// Built-in smart lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Smart {
    /// Due today or overdue (and not deferred).
    #[default]
    Today,
    /// Due within the next 7 days.
    Upcoming,
    /// Everything not done.
    All,
    /// Important or high priority.
    Important,
    /// No due date.
    Someday,
    /// Completed tasks.
    Completed,
}

impl Smart {
    pub const ALL: [Smart; 6] =
        [Smart::Today, Smart::Upcoming, Smart::All, Smart::Important, Smart::Someday, Smart::Completed];
    pub fn label(self) -> &'static str {
        match self {
            Smart::Today => "Today",
            Smart::Upcoming => "Next 7 days",
            Smart::All => "All tasks",
            Smart::Important => "Important",
            Smart::Someday => "Someday",
            Smart::Completed => "Completed",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            Smart::Today => "☀",
            Smart::Upcoming => "📅",
            Smart::All => "☰",
            Smart::Important => "★",
            Smart::Someday => "☁",
            Smart::Completed => "✔",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortBy {
    #[default]
    Manual,
    Due,
    Priority,
    Title,
    Created,
}

impl SortBy {
    pub const ALL: [SortBy; 5] = [SortBy::Manual, SortBy::Due, SortBy::Priority, SortBy::Title, SortBy::Created];
    pub fn label(self) -> &'static str {
        match self {
            SortBy::Manual => "Manual",
            SortBy::Due => "Due date",
            SortBy::Priority => "Priority",
            SortBy::Title => "Title",
            SortBy::Created => "Created",
        }
    }
}

pub const TOOLTIP_DELAY_MS: std::ops::RangeInclusive<u16> = 100..=3000;

/// Which typeface each part of the window uses. Choices are ids from
/// `fonts::Preset::id` or `file:` and an absolute path, so a choice this
/// build doesn't know falls back instead of breaking `settings.json`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct FontSettings {
    /// Pick fonts per area; otherwise the interface font is used for all
    /// text, and only code has its own.
    pub per_area: bool,
    pub interface: String,
    pub notes: String,
    pub headings: String,
    pub code: String,
    /// Font files the user added (absolute paths), offered in every menu.
    pub files: Vec<String>,
    /// Each file's size and modification time when it passed the font check
    /// (`fonts::stamp`). A file that changed since is not used until checked again.
    pub checked: std::collections::BTreeMap<String, String>,
}

impl Default for FontSettings {
    fn default() -> Self {
        Self {
            per_area: false,
            interface: "system".into(),
            notes: "system".into(),
            headings: "system".into(),
            code: "builtin".into(),
            files: Vec::new(),
            checked: Default::default(),
        }
    }
}
pub const MAX_REMINDER_SNOOZE_MIN: u32 = 24 * 60;

/// How large the pictures in a note are when an assistant reads it: larger
/// ones show more and take more of its attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum PictureSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl PictureSize {
    pub const ALL: [PictureSize; 3] = [PictureSize::Small, PictureSize::Medium, PictureSize::Large];
    pub fn label(self) -> &'static str {
        match self {
            PictureSize::Small => "Small",
            PictureSize::Medium => "Medium",
            PictureSize::Large => "Large",
        }
    }
    /// The longest side, in pixels.
    pub fn side(self) -> u32 {
        match self {
            PictureSize::Small => 512,
            PictureSize::Medium => 1024,
            PictureSize::Large => 1568,
        }
    }
}

/// Where assistants may take pictures from, besides the notes folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum PictureSource {
    /// This computer and the web.
    #[default]
    Anywhere,
    Computer,
    /// Only `McpSettings::picture_folders`.
    Folders,
}

impl PictureSource {
    pub const ALL: [PictureSource; 3] = [PictureSource::Anywhere, PictureSource::Computer, PictureSource::Folders];
    pub fn label(self) -> &'static str {
        match self {
            PictureSource::Anywhere => "Anywhere",
            PictureSource::Computer => "This computer",
            PictureSource::Folders => "Picked folders",
        }
    }
}

/// What AI assistants may do through `magnetite mcp` (see `mcp::access`).
/// Assistants are off until the user turns them on. Each field missing from
/// a saved file takes its recommended value, so a permission added later
/// starts at its recommendation: on for reading and adding, off for anything
/// that deletes, can't be restored, or rearranges notes (and rewrites the
/// links in others).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSettings {
    /// Off (the default): the window doesn't listen for assistants and
    /// `magnetite mcp` refuses every call. Old servers must see their
    /// default (off) after the window upgrades the folder's permissions.
    #[serde(rename = "enabled_v3", alias = "enabled_v2", alias = "enabled")]
    pub enabled: bool,
    pub tasks_read: bool,
    pub tasks_add: bool,
    pub tasks_change: bool,
    /// Move tasks and lists to the archive, and bring them back.
    pub tasks_archive: bool,
    /// Run the focus timer and log sessions.
    pub tasks_focus: bool,
    pub tasks_delete: bool,
    pub calendar_read: bool,
    pub calendar_add: bool,
    pub calendar_change: bool,
    pub calendar_archive: bool,
    pub calendar_delete: bool,
    pub notes_read: bool,
    pub notes_pictures: bool,
    pub picture_size: PictureSize,
    /// Where pictures to look at and to add to notes may come from.
    pub pictures_from: PictureSource,
    /// Folders assistants look for pictures in. The user picks each in the
    /// system's chooser.
    pub picture_folders: Vec<String>,
    pub notes_add: bool,
    pub notes_change: bool,
    pub notes_move: bool,
    pub notes_delete: bool,
    /// Keep a list of what assistants did (`mcp::activity`).
    pub activity: bool,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            // Nothing connects until the user lets assistants in.
            enabled: false,
            tasks_read: true,
            tasks_add: true,
            // Tasks keep their earlier versions.
            tasks_change: true,
            tasks_archive: true,
            tasks_focus: true,
            tasks_delete: false,
            calendar_read: true,
            calendar_add: true,
            // Events keep earlier versions too, but a permission people
            // already have as off isn't widened for them.
            calendar_change: false,
            calendar_archive: false,
            calendar_delete: false,
            notes_read: true,
            notes_pictures: true,
            picture_size: PictureSize::Medium,
            pictures_from: PictureSource::Anywhere,
            picture_folders: Vec::new(),
            notes_add: true,
            // Replaced text stays in the note's history.
            notes_change: true,
            // Rewrites links in other notes, and rearranges the user's own.
            notes_move: false,
            // To the trash, but a folder takes everything in it along.
            notes_delete: false,
            activity: true,
        }
    }
}

/// The assistants' permissions from a settings file. One saved before
/// archiving and the focus timer had their own takes what it says of
/// changes: someone who lets assistants only look keeps it that way.
fn read_mcp<'de, D: serde::Deserializer<'de>>(d: D) -> Result<McpSettings, D::Error> {
    let saved = serde_json::Value::deserialize(d)?;
    let new = |field: &str| saved.get(field).is_none();
    let (archive, focus, calendar) = (new("tasks_archive"), new("tasks_focus"), new("calendar_archive"));
    let mut s: McpSettings = serde_json::from_value(saved).map_err(serde::de::Error::custom)?;
    if archive {
        s.tasks_archive = s.tasks_change;
    }
    if focus {
        s.tasks_focus = s.tasks_change;
    }
    if calendar {
        s.calendar_archive = s.calendar_change;
    }
    Ok(s)
}

/// The section the window opens in. Saved as its [`StartSection::id`], so a
/// value this build doesn't know falls back instead of breaking the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartSection {
    Tasks,
    Calendar,
    Notes,
    /// Whichever section was open when Magnetite last closed.
    Last,
}

impl StartSection {
    pub const ALL: [StartSection; 4] = [StartSection::Tasks, StartSection::Calendar, StartSection::Notes, StartSection::Last];

    pub fn id(self) -> &'static str {
        match self {
            StartSection::Tasks => "tasks",
            StartSection::Calendar => "calendar",
            StartSection::Notes => "notes",
            StartSection::Last => "last",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StartSection::Tasks => "Tasks",
            StartSection::Calendar => "Calendar",
            StartSection::Notes => "Notes",
            StartSection::Last => "Where I left off",
        }
    }

    /// The choice saved as `id`; anything else means Tasks.
    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|s| s.id() == id).unwrap_or(StartSection::Tasks)
    }
}

/// What a second pane opens with. Saved as its [`SplitOpens::id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SplitOpens {
    /// What it showed when it was closed.
    Last,
    Tasks,
    Calendar,
    Notes,
}

impl SplitOpens {
    pub const ALL: [SplitOpens; 4] = [SplitOpens::Last, SplitOpens::Tasks, SplitOpens::Calendar, SplitOpens::Notes];

    pub fn id(self) -> &'static str {
        match self {
            SplitOpens::Last => "last",
            SplitOpens::Tasks => "tasks",
            SplitOpens::Calendar => "calendar",
            SplitOpens::Notes => "notes",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SplitOpens::Last => "What it showed last",
            SplitOpens::Tasks => "Tasks",
            SplitOpens::Calendar => "Calendar",
            SplitOpens::Notes => "Notes",
        }
    }

    /// The choice saved as `id`; anything else means what it showed last.
    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|s| s.id() == id).unwrap_or(SplitOpens::Last)
    }
}

/// How a task's due time starts out when it is given one. Saved as its
/// [`DueStart::id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DueStart {
    /// Some time from now ([`Settings::due_after_min`]).
    FromNow,
    /// The same time of day every time ([`Settings::due_at_min`]).
    SetTime,
}

impl DueStart {
    pub const ALL: [DueStart; 2] = [DueStart::FromNow, DueStart::SetTime];

    pub fn id(self) -> &'static str {
        match self {
            DueStart::FromNow => "from_now",
            DueStart::SetTime => "set_time",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DueStart::FromNow => "Some time from now",
            DueStart::SetTime => "A set time",
        }
    }

    /// The choice saved as `id`; anything else means some time from now.
    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|s| s.id() == id).unwrap_or(DueStart::FromNow)
    }
}

/// What the top bar shows besides the sidebar button and Settings. Each part
/// a saved file doesn't mention is shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TopBar {
    /// The search field (the command palette still opens with its keys).
    pub search: bool,
    /// The saved check mark and "Saving…" (problems still show as messages).
    pub save_status: bool,
    /// The split screen button.
    pub split: bool,
}

impl Default for TopBar {
    fn default() -> Self {
        Self { search: true, save_status: true, split: true }
    }
}

/// What a task shows under its title, in lists and on board cards. Tags have
/// their own switch (`Settings::show_task_tags`), which is older. Each part a
/// saved file doesn't mention is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskDetails {
    pub due: bool,
    pub repeat: bool,
    pub reminder: bool,
    pub subtasks: bool,
    /// The task's own notes and the note it links to.
    pub notes: bool,
    pub estimate: bool,
    /// How many focus sessions the task had.
    pub focus: bool,
    /// The task's list, where the view doesn't already say it.
    pub list: bool,
}

impl Default for TaskDetails {
    fn default() -> Self {
        Self { due: true, repeat: true, reminder: true, subtasks: true, notes: true, estimate: true, focus: true, list: true }
    }
}

/// How long a message stays in the corner, in seconds.
pub const TOAST_SECS: std::ops::RangeInclusive<f32> = 2.0..=20.0;
/// Slowest and fastest scrolling, in percent.
pub const SCROLL_SPEED: std::ops::RangeInclusive<f32> = 25.0..=400.0;
/// How often Notes looks for changes made in other apps, in seconds.
pub const NOTES_RESCAN_SECS: std::ops::RangeInclusive<u32> = 2..=120;
/// Rescans more often than this cost noticeable CPU and disk time with many notes.
pub const NOTES_RESCAN_QUICK: u32 = 5;
/// The daily notes notebook when none (or no usable name) is chosen.
pub const DEFAULT_DAILY_NOTEBOOK: &str = "Daily";
/// Longest name the daily notes notebook, or a folder it is in, may have.
pub const DAILY_NOTEBOOK_CHARS: usize = 60;

/// `name` if it can be the daily notes notebook: a folder of the notes
/// folder, or one in it (`School/Daily`), not hidden, not a picture folder,
/// nothing that leads elsewhere. Surrounding spaces are dropped.
pub fn clean_notebook_name(name: &str) -> Option<String> {
    // The rules every folder name in Notes follows; a name they would have
    // to change (a leading dot, a Windows device name) is refused rather
    // than quietly turned into another folder.
    let clean = |part: &str| {
        let wanted = part.split_whitespace().collect::<Vec<_>>().join(" ");
        crate::notes::store::sanitize_component(&wanted).filter(|clean| {
            *clean == wanted && clean.chars().count() <= DAILY_NOTEBOOK_CHARS && !clean.to_ascii_lowercase().ends_with(".assets")
        })
    };
    let parts: Vec<String> = name.split('/').map(clean).collect::<Option<_>>()?;
    // Its notes are one level below it.
    (parts.len() < crate::notes::store::MAX_DEPTH).then(|| parts.join("/"))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// UI zoom factor (1.0 = 100%).
    pub zoom: f32,
    pub tool_tips: bool,
    pub tooltip_delay_ms: u16,
    /// The task view. On disk it is one that older versions know; the view
    /// itself is `task_view`.
    #[serde(serialize_with = "ViewMode::serialize_known", deserialize_with = "ViewMode::deserialize_known")]
    pub view: ViewMode,
    pub sort: SortBy,
    /// Smart list selected when the app starts.
    pub startup_list: Smart,
    /// The sidebar shows the folders inside each list under it.
    pub sidebar_list_folders: bool,
    pub compact_task_rows: bool,
    pub show_task_tags: bool,
    /// Lists keep their completed tasks, in a group at the bottom. Off hides
    /// them in lists, the matrix and the task calendar (`AppState::shows_completed`).
    pub show_completed: bool,
    pub week_starts_monday: bool,
    /// A task with no explicit urgency counts as urgent when due within N days.
    pub auto_urgent_days: u32,
    /// Completed tasks older than this many days are moved to `archive.jsonl`
    /// and dropped from memory. 0 = never.
    pub auto_archive_days: u32,
    pub notifications: bool,
    /// The quick add reminder of settings saved before every task with a due
    /// date had one (`task_reminder_min`). Read once, never written.
    #[serde(rename = "default_reminder_min", skip_serializing)]
    pub legacy_reminder_min: Option<u32>,
    /// Length of the first snooze option on a reminder alert.
    pub reminder_snooze_min: u32,
    pub pomodoro_auto_start_breaks: bool,
    pub pomodoro_auto_start_focus: bool,
    pub pomodoro_work_min: u32,
    pub pomodoro_short_break_min: u32,
    pub pomodoro_long_break_min: u32,
    pub pomodoro_long_every: u32,
    pub editor_show_toolbar: bool,
    pub editor_show_word_count: bool,
    pub editor_continue_lists: bool,
    pub editor_show_outline: bool,
    /// Edit notes as Markdown source instead of formatted text.
    pub editor_markdown: bool,
    /// Editor body font size in points ([`NOTE_FONT_SIZE`]).
    pub editor_font_size: f32,
    /// Maximum width of the note text column (readability), in points
    /// ([`NOTE_WIDTH`]).
    pub editor_max_width: f32,
    /// Zoom of a note's page ([`page::ZOOM`]), apart from the whole window's.
    pub note_zoom: f32,
    /// The space between the edges of a note's page and its text.
    pub note_margins: page::Margins,
    /// The margins of a printed page.
    pub paper_margins: page::PaperMargins,
    /// The zoom percentage under the note.
    pub editor_show_zoom: bool,
    /// Pinching, or ⌘ (Ctrl) with the scroll wheel, zooms the note.
    pub note_zoom_pointer: bool,
    /// Typing `[[` in a note lists notes and headings to link to.
    pub link_suggestions: bool,
    /// How many suggestions that list shows at most.
    pub link_suggestion_rows: u32,
    /// Moving or renaming a note rewrites the links that lead to it.
    pub link_auto_update: bool,
    /// The side panel lists the notes that link to the open note.
    pub editor_show_backlinks: bool,
    /// Rule the note page like notebook paper. Only drawn, never saved in a note.
    pub editor_notebook_paper: bool,
    /// The marks of bulleted lists, by level. Only drawn, never saved in a note.
    #[serde(deserialize_with = "read_or_default")]
    pub editor_bullets: Bullets,
    /// How far in each level of a list is, in percent of the usual
    /// ([`LIST_INDENT_PCT`]).
    pub editor_list_indent: u32,
    /// Cross out finished checklist items in notes.
    pub editor_cross_out: bool,
    /// Underline misspelled words in notes and task text, with the
    /// computer's own spell checker (`spell`).
    pub spell_check: bool,
    /// Autosave interval: seconds after a change that tasks and the calendar
    /// are saved, and after a pause in typing that a note is.
    pub autosave_secs: f32,
    /// Typefaces of the interface, note text, headings and code (`fonts`).
    pub fonts: FontSettings,
    /// `system_fonts` from settings saved before font choices existed:
    /// `false` asked for egui's own font. Read once, never written.
    #[serde(rename = "system_fonts", skip_serializing)]
    pub legacy_system_fonts: Option<bool>,
    /// Accent colour.
    pub accent: [u8; 3],
    /// Sidebar width (points).
    pub sidebar_width: f32,
    /// The left pane's part of a split screen.
    pub split_ratio: f32,
    /// What a second pane opens with (a [`SplitOpens::id`]).
    pub split_opens: String,
    /// Use the system's standard title bar instead of the integrated one.
    /// Read when the window is created, so a change applies on the next launch.
    pub standard_title_bar: bool,
    /// The app icon's colourway (`app_icon::CHOICES`); unknown ids show the
    /// default, and a value that isn't text reads as the default rather than
    /// setting the whole file aside.
    #[serde(deserialize_with = "read_icon")]
    pub app_icon: String,
    /// The Tasks, Calendar and Notes sections. At least one stays on;
    /// turning one off hides it but keeps its data.
    pub tasks_section: bool,
    pub notes_section: bool,
    pub calendar_section: bool,
    /// Calendar section layout.
    pub calendar_view: CalendarView,
    /// Hour the Day and Week grids scroll to when opened.
    pub calendar_day_start: u8,
    /// Height of one hour in the Day and Week grids, in points.
    pub calendar_hour_height: f32,
    /// Show Saturday and Sunday in the Week grid.
    pub calendar_weekends: bool,
    /// Length of a new event, in minutes.
    pub calendar_event_minutes: u32,
    /// Alert for new events, in minutes before the start.
    pub calendar_alert_min: Option<u32>,
    /// Order and visibility of the sidebar items of each section.
    pub task_sidebar: crate::customize::SidebarLayout,
    pub note_sidebar: crate::customize::SidebarLayout,
    /// Tools on the Markdown toolbar, in order (ids from `customize::Tool`).
    pub note_toolbar: Vec<String>,
    /// See `customize::update_toolbar`; 0 in settings from before it.
    #[serde(default)]
    pub toolbar_version: u8,
    /// Where images dropped into a note are kept.
    pub image_storage: ImageStorage,
    /// The shared image folder, relative to the notes folder (`ImageStorage::SharedFolder`).
    pub image_folder: String,
    /// How the files of notes and folders are named.
    #[serde(deserialize_with = "read_or_default")]
    pub file_names: crate::notes::names::FileNames,
    /// How images show in notes.
    pub image_display: ImageDisplay,
    /// Widest an image is shown, as a share of the text column (percent).
    pub image_width: u8,
    /// Tallest an image is shown, in points.
    pub image_max_height: f32,
    /// Text goes beside the images that have a side (`![a|left](…)`).
    pub image_beside: bool,
    /// Where images added to a note go.
    pub image_place: ImagePlace,
    /// Images are resized and moved with the mouse.
    pub image_mouse: bool,
    /// Toolbars of the other document kinds, by `format::Kind` id. A kind
    /// that isn't listed has its default tools.
    pub format_toolbars: std::collections::BTreeMap<String, Vec<String>>,
    /// The kind new notes are written in (a `format::Kind` id).
    pub note_format: String,
    /// Edit plain text files with the Markdown tools, styling and reading view.
    pub markdown_in_text: bool,
    /// Keyboard shortcuts that differ from the defaults: action id → key names
    /// (see `shortcuts`). An empty list turns an action's shortcut off.
    pub shortcuts: std::collections::BTreeMap<String, Vec<String>>,
    /// AI assistant access (Settings > AI assistants).
    #[serde(deserialize_with = "read_mcp")]
    pub mcp: McpSettings,
    /// Ask GitHub for a new version while the window is open, as often as
    /// `update_frequency` says (`updates`). Off unless chosen.
    pub check_for_updates: bool,
    /// The day of the last automatic check.
    pub update_checked_on: Option<NaiveDate>,

    // Settings overhaul. A field missing from a saved file takes its default,
    // and every read goes through a method or a parser that falls back, so a
    // hand-edited value can't break the window.
    /// The section the window opens in (a [`StartSection::id`]).
    pub startup_section: String,
    /// The section open when the window last changed sections, for
    /// [`StartSection::Last`] (a [`StartSection::id`] other than "last").
    pub last_section: String,
    /// Folder-relative navigation for "Where I left off".
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub resume: Option<crate::state::Resume>,
    /// Show times as 15:30 instead of 3:30pm.
    pub clock_24h: bool,
    /// No animations: menus, panels and scrolling change at once.
    pub reduce_motion: bool,
    // Scrolling (read through `Settings::scroll_speed` and `wheel_glides`).
    /// A mouse wheel's notch glides to its end instead of jumping there.
    pub smooth_scrolling: bool,
    /// How far a mouse wheel scrolls, in percent.
    pub wheel_speed: f32,
    /// How far a trackpad scrolls, in percent of what it sends.
    pub trackpad_speed: f32,
    /// Seconds a message stays in the corner (errors stay twice as long).
    pub toast_secs: f32,
    /// What the top bar shows.
    pub top_bar: TopBar,
    /// The focus timer: off hides it everywhere and stops a running session.
    pub focus_timer: bool,
    /// Details shown under a task's title.
    pub task_details: TaskDetails,
    /// What the board's columns are (a `kanban::GroupBy` id).
    pub board_group: String,
    /// Notebook that holds the daily notes: its path in the notes folder.
    pub daily_notebook: String,
    /// A new daily note lists the open tasks due that day.
    pub daily_note_tasks: bool,
    /// Seconds between looks at the notes folder for changes made in other apps.
    pub notes_rescan_secs: u32,
    /// Full days in Notes trash before permanent removal. Zero keeps items indefinitely.
    pub trash_retention_days: u32,
    /// The running timer counts seconds; off, it shows minutes and the top
    /// bar redraws once a minute instead of every second.
    pub pomodoro_show_seconds: bool,
    /// The running timer shows the name of the task it is for.
    pub pomodoro_show_task: bool,
    /// A finished focus session is added to its task's count.
    pub pomodoro_count_sessions: bool,
    /// A desktop notification when a focus session or a break ends.
    pub pomodoro_notify: bool,

    // Themes and the look (Settings > Appearance). Ids that this build
    // doesn't know fall back to Magnetite's own themes.
    /// The theme used while the window is light (a `theme::Theme` id).
    pub light_theme: String,
    /// The theme used while the window is dark (a `theme::Theme` id).
    pub dark_theme: String,
    /// Colours changed in the theme editor: theme id, then colour id
    /// (`theme::Token::id`), then `#rrggbb`. Anything unreadable is ignored.
    pub theme_colors: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    /// How round corners are, in points (read through [`Settings::corners`]).
    pub corner_radius: f32,
    /// How much room controls get (a `theme::Density` id).
    pub density: String,

    // When the automatic update check runs (Settings > Updates).
    /// How often (an `updates::Frequency` id).
    pub update_frequency: String,
    /// The day of the week for weekly checks, 0 = Monday.
    pub update_weekday: u8,
    /// The hour of the day a check waits for (0 to 23), or `None` for any time.
    pub update_hour: Option<u8>,
    /// Offer to back up the Magnetite folder and this version before an
    /// update (`updates::backup`).
    pub backup_before_update: bool,
    /// The folder backups go in; empty for "Magnetite Backups" beside the
    /// Magnetite folder.
    pub backup_folder: String,

    // The Plan view (Tasks).
    /// The task view as a [`ViewMode::id`], written from `view` when saved
    /// and read over it when loaded, so the Plan view (which `view` can't
    /// hold on disk) is remembered. Read `view`, not this. Missing from a
    /// file (older versions) it is empty, so that file's `view` counts.
    #[serde(default)]
    pub task_view: String,
    /// What the Plan view shows: a day, a week or a month (a `plan::Span` id).
    pub plan_span: String,
    /// The Plan view lists the tasks still to plan beside the days.
    pub plan_tray: bool,

    /// The Completed group in task lists is open rather than closed.
    pub completed_open: bool,
    // The due time a task starts with (read through `Settings::default_due_time`).
    /// Some time from now or a set time (a [`DueStart::id`]).
    pub due_start: String,
    /// Minutes from now, for [`DueStart::FromNow`].
    pub due_after_min: u32,
    /// Minutes after midnight, for [`DueStart::SetTime`].
    pub due_at_min: u32,

    // Automatic task reminders (see `reminders`).
    /// Minutes before its due time that a task reminds; `None` is never.
    pub task_reminder_min: Option<u32>,
    /// Days before its due date that a task with no time reminds.
    pub day_reminder_days: Option<u32>,
    /// The hour of day it does.
    pub day_reminder_hour: u8,

    /// Creating a task shows its details beside the tasks: while it is typed
    /// in the add-task box, and after it is added anywhere.
    pub new_task_details: bool,

    /// Select all takes the caret's line (or table cell) first, and the
    /// whole note when it's already selected.
    pub editor_select_line_first: bool,
    /// Table columns are drawn left, centred or right as the table's divider
    /// row says; off, all of them left. Never changes a note.
    pub editor_align_columns: bool,
    /// Turn Markdown typed in formatted editing ("# ", "[ ] ", "**bold**")
    /// into what it stands for.
    pub editor_format_as_you_type: bool,
    /// Bold and the like, with nothing selected, change the word the caret
    /// is in instead of what is typed next.
    pub editor_format_word: bool,
    /// `==text==` is highlighted text; off, it shows as it is written.
    pub text_highlighting: bool,
    /// LaTeX between dollar signs in a note shows as an equation.
    pub note_equations: bool,
    /// Markdown source shows the equation the caret is in as it will look.
    pub equation_preview: bool,
    /// Pastes leave out the formatting of what was copied (Shift swaps it).
    pub editor_paste_plain: bool,
    /// Clear formatting also turns headings into text,
    pub clear_headings: bool,
    /// takes lines out of lists and quotes,
    pub clear_lists: bool,
    /// and removes links.
    pub clear_links: bool,
    /// The format painter copies a line's heading or list too.
    pub paint_lines: bool,

    /// The text cursor.
    pub caret: crate::caret::CaretSettings,

    // The counter under a note (`notes::count`); `editor_show_word_count`
    // turns it off.
    /// What it shows, in order (`count::Count` ids).
    pub note_counts: crate::customize::SidebarLayout,
    /// Selected text is counted on its own.
    pub count_selection: bool,
    /// Formatting symbols count as text.
    pub count_markup: bool,
    /// Words read in a minute (read through [`Settings::reading_speed`]).
    pub reading_wpm: u32,

    /// Code blocks in notes.
    pub code_blocks: CodeBlocks,

    /// Drawings in notes.
    pub drawing: DrawingSettings,

    /// Notes are edited with Vim's keys (see `notes::vim`).
    pub vim_mode: bool,
    /// With Vim mode, notes open in insert mode instead of normal mode.
    pub vim_start_insert: bool,
    /// Two letters that leave insert mode as Escape does; empty for none.
    pub vim_escape: String,
    /// `j` and `k` go by the rows on screen instead of whole lines.
    pub vim_rows: bool,
    /// Yanking, deleting and putting use the clipboard.
    pub vim_clipboard: bool,
    /// Vim's Control keys (Ctrl+D, Ctrl+F, ...) come before the app's own.
    pub vim_ctrl_keys: bool,

    /// Order and visibility of the sections of each home page.
    pub task_home: crate::customize::SidebarLayout,
    pub calendar_home: crate::customize::SidebarLayout,
    pub note_home: crate::customize::SidebarLayout,
    /// Tasks opens on its home page instead of `startup_list`.
    pub startup_task_home: bool,
    /// The Calendar section shows its home page instead of `calendar_view`.
    pub calendar_at_home: bool,

    /// The command bar.
    pub command_bar: crate::palette::config::CommandBar,
}

/// How code blocks in notes look, and what typing in one does. Read through
/// `notes::code`, which falls back where a hand-edited value makes no sense.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeBlocks {
    /// Colour code by its language, in code files too.
    pub highlight: bool,
    /// The language and the copy button always show above the code; off, they
    /// show over it while the pointer is on it.
    pub bar: bool,
    pub line_numbers: bool,
    /// Lines too long for the page go on below instead of scrolling sideways.
    pub wrap: bool,
    /// Size of the code, as a share of the note text's ([`CODE_SIZE_PCT`]).
    pub size: u8,
    /// What Tab types: [`CODE_INDENTS`].
    pub indent: String,
    /// The language of a new code block: a `notes::syntax` id, empty for
    /// plain text, or [`CODE_LANGUAGE_LAST`].
    pub language: String,
}

/// Size of code as a share of the note text's, in percent.
pub const CODE_SIZE_PCT: std::ops::RangeInclusive<u8> = 60..=140;
/// What Tab types in a code block, by the id saved: what the block or its
/// language uses, or always the same.
pub const CODE_INDENTS: [(&str, &str); 4] = [("auto", "Automatic"), ("2", "2 spaces"), ("4", "4 spaces"), ("tab", "Tab")];
/// New code blocks take the language of the one before them in the note.
pub const CODE_LANGUAGE_LAST: &str = "last";

impl Default for CodeBlocks {
    fn default() -> Self {
        Self {
            highlight: true,
            bar: true,
            line_numbers: false,
            wrap: false,
            size: 95,
            indent: CODE_INDENTS[0].0.to_owned(),
            language: CODE_LANGUAGE_LAST.to_owned(),
        }
    }
}

/// How a tool of the drawing canvas draws, as last used.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrawingTool {
    /// `#rrggbb`, with two more digits when it is see-through.
    pub color: String,
    /// Of its lines, or the size of its text, in points.
    pub width: f32,
    pub dash: String,
    /// Inside its shapes; empty for nothing.
    pub fill: String,
}

/// Drawings in notes (`notes::drawing`). Values that make no sense fall
/// back where they are used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrawingSettings {
    /// Drawings can be made and edited; off, they are only pictures.
    pub on: bool,
    /// A new canvas: one of [`DRAWING_CANVASES`].
    pub canvas: String,
    /// One of [`DRAWING_PAPERS`].
    pub paper: String,
    /// `notes::drawing::Pattern`.
    pub pattern: String,
    /// One of [`DRAWING_SMOOTHING`].
    pub smoothing: String,
    /// The pen's line is thicker where it is pressed harder or goes slower.
    pub vary: bool,
    /// The picture is only as large as what is drawn.
    pub trim: bool,
    /// Pixels for each point of the picture ([`DRAWING_SHARPNESS`]).
    pub sharpness: u8,
    /// The colours to pick from, changed by right-clicking one.
    pub colors: Vec<String>,

    // How the canvas was last used.
    pub pen: DrawingTool,
    pub highlighter: DrawingTool,
    pub shapes: DrawingTool,
    pub text: DrawingTool,
    pub eraser_width: f32,
    pub erase_parts: bool,
    pub snap: bool,
}

/// Sizes of a new canvas, in points.
pub const DRAWING_CANVASES: [(&str, &str, [f32; 2]); 5] = [
    ("small", "Small", [480.0, 320.0]),
    ("medium", "Medium", [800.0, 500.0]),
    ("large", "Large", [1200.0, 800.0]),
    ("wide", "Wide", [1200.0, 480.0]),
    ("tall", "Tall", [800.0, 1100.0]),
];
/// Papers to draw on: id (a colour), name.
pub const DRAWING_PAPERS: [(&str, &str); 4] = [("#ffffff", "White"), ("#fbf6e9", "Cream"), ("#1e1f24", "Dark"), ("#00000000", "See-through")];
/// How much a pen's shakes are evened out.
pub const DRAWING_SMOOTHING: [(&str, &str, f32); 3] = [("none", "Off", 0.0), ("light", "Light", 0.45), ("strong", "Strong", 0.75)];
pub const DRAWING_SHARPNESS: std::ops::RangeInclusive<u8> = 1..=3;
/// The colours to draw with, to begin with.
pub const DRAWING_COLORS: [&str; 8] = ["#1f1f24", "#8a8f98", "#e03131", "#f08c00", "#ffd43b", "#2f9e44", "#1c7ed6", "#9c36b5"];

impl Default for DrawingSettings {
    fn default() -> Self {
        let tool = |color: &str, width| DrawingTool { color: color.to_owned(), width, dash: String::new(), fill: String::new() };
        Self {
            on: true,
            canvas: "medium".to_owned(),
            paper: DRAWING_PAPERS[0].0.to_owned(),
            pattern: "blank".to_owned(),
            smoothing: "light".to_owned(),
            vary: false,
            trim: true,
            sharpness: 2,
            colors: DRAWING_COLORS.map(str::to_owned).to_vec(),
            pen: tool(DRAWING_COLORS[0], 3.0),
            highlighter: tool("#ffd43b73", 18.0),
            shapes: tool(DRAWING_COLORS[0], 3.0),
            text: tool(DRAWING_COLORS[0], 20.0),
            eraser_width: 16.0,
            erase_parts: false,
            snap: false,
        }
    }
}

/// Slowest and fastest reading speed, in words a minute.
pub const READING_WPM: std::ops::RangeInclusive<u32> = 50..=1000;

/// Longest lead of an automatic reminder, in days.
pub const MAX_REMINDER_DAYS: u32 = 28;

/// How one note is shown and edited: the app's settings, and over them the
/// note's own ([`Settings::note_look`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteLook {
    /// Edit its Markdown source instead of formatted text.
    pub markdown: bool,
    /// At 100% zoom.
    pub font_size: f32,
    /// At 100% zoom.
    pub max_width: f32,
    pub zoom: f32,
    pub margins: page::Margins,
    pub paper: bool,
    pub outline: bool,
    pub spell_check: bool,
    pub lists: ListLook,
}

impl Settings {
    /// When a task due then reminds on its own: the early moment, and the
    /// one it falls back to when that has passed (the due time, or the
    /// reminder hour of the due day). `None` when Settings asks for none.
    pub fn automatic_reminder(&self, due: Option<NaiveDate>, time: Option<NaiveTime>) -> Option<(NaiveDateTime, NaiveDateTime)> {
        let day = due?;
        let (at, lead) = match time {
            Some(time) => (day.and_time(time), Duration::minutes(self.task_reminder_min?.into())),
            None => (day.and_hms_opt(self.day_reminder_hour.min(23).into(), 0, 0)?, Duration::days(self.day_reminder_days?.into())),
        };
        Some((at.checked_sub_signed(lead).unwrap_or(at), at))
    }

    /// The kind new notes are written in. An unknown saved value means Markdown.
    pub fn note_kind(&self) -> crate::notes::format::Kind {
        crate::notes::format::Kind::from_id(&self.note_format)
            .filter(|k| crate::notes::format::Kind::NOTES.contains(k))
            .unwrap_or(crate::notes::format::Kind::Markdown)
    }

    /// What task rows and board cards show (Settings > Tasks > Details
    /// shown); focus sessions only while the focus timer is on.
    pub fn shown_task_details(&self) -> TaskDetails {
        TaskDetails { focus: self.task_details.focus && self.focus_timer, ..self.task_details }
    }

    pub fn split_opens(&self) -> SplitOpens {
        SplitOpens::from_id(&self.split_opens)
    }

    pub fn start_section(&self) -> StartSection {
        StartSection::from_id(&self.startup_section)
    }

    pub fn due_start(&self) -> DueStart {
        DueStart::from_id(&self.due_start)
    }

    /// The due time a task on `day` starts with when it is given one, so it
    /// isn't due the moment it is set. A set time that has passed today gives
    /// way to an hour from now. It stays on `day`: late in the evening the
    /// last minute of the day stands in for a time after midnight.
    pub fn default_due_time(&self, day: NaiveDate, now: NaiveDateTime) -> NaiveTime {
        use chrono::Timelike;
        let set = minute_of_day(self.due_at_min);
        let after = match self.due_start() {
            DueStart::SetTime if day != now.date() || set > now.time() => return set,
            DueStart::SetTime => 60,
            DueStart::FromNow => self.due_after_min.clamp(1, 24 * 60),
        };
        // Up to the next five minutes: 2:07 and an hour is 3:10.
        let now_min = now.time().num_seconds_from_midnight() / 60;
        minute_of_day((now_min + after).next_multiple_of(5))
    }

    /// `at`, or a time still to come today when it has already passed. For
    /// reminders whose time of day wasn't chosen, which would go off at once.
    pub fn upcoming_reminder(&self, at: NaiveDateTime, now: NaiveDateTime) -> NaiveDateTime {
        if at > now {
            return at;
        }
        let today = now.date();
        // In the last minute of the day nothing later is left of it.
        let soon = now.checked_add_signed(chrono::Duration::minutes(1)).unwrap_or(now);
        today.and_time(self.default_due_time(today, now)).max(soon)
    }

    /// How long an ordinary message stays in the corner.
    pub fn toast_life(&self) -> std::time::Duration {
        let secs = if self.toast_secs.is_finite() { self.toast_secs.clamp(*TOAST_SECS.start(), *TOAST_SECS.end()) } else { 4.5 };
        std::time::Duration::from_secs_f32(secs)
    }

    /// How far a trackpad (or else a mouse wheel) scrolls: 1.0 is as sent.
    pub fn scroll_speed(&self, trackpad: bool) -> f32 {
        let percent = if trackpad { self.trackpad_speed } else { self.wheel_speed };
        if percent.is_finite() { percent.clamp(*SCROLL_SPEED.start(), *SCROLL_SPEED.end()) / 100.0 } else { 1.0 }
    }

    /// Whether a mouse wheel glides: not with Reduce motion on.
    pub fn wheel_glides(&self) -> bool {
        self.smooth_scrolling && !self.reduce_motion
    }

    /// How often Notes looks for changes made in other apps.
    pub fn notes_rescan(&self) -> std::time::Duration {
        let secs = self.notes_rescan_secs.clamp(*NOTES_RESCAN_SECS.start(), *NOTES_RESCAN_SECS.end());
        std::time::Duration::from_secs(u64::from(secs))
    }

    /// Words read in a minute, for the reading time of notes.
    pub fn reading_speed(&self) -> u32 {
        self.reading_wpm.clamp(*READING_WPM.start(), *READING_WPM.end())
    }

    /// How round corners are, in points.
    pub fn corners(&self) -> f32 {
        if self.corner_radius.is_finite() { self.corner_radius.clamp(*crate::theme::CORNERS.start(), *crate::theme::CORNERS.end()) } else { 6.0 }
    }

    pub fn density(&self) -> crate::theme::Density {
        crate::theme::Density::from_id(&self.density)
    }

    /// How a note with these settings of its `own` looks.
    pub fn note_look(&self, own: crate::notes::marks::NoteOwn) -> NoteLook {
        NoteLook {
            markdown: own.markdown.unwrap_or(self.editor_markdown),
            font_size: own.font_size.unwrap_or(self.editor_font_size),
            max_width: own.max_width.unwrap_or(self.editor_max_width),
            zoom: own.zoom.unwrap_or(self.note_zoom),
            margins: own.margins.unwrap_or(self.note_margins),
            paper: own.paper.unwrap_or(self.editor_notebook_paper),
            outline: own.outline.unwrap_or(self.editor_show_outline),
            spell_check: own.spell_check.unwrap_or(self.spell_check),
            lists: ListLook {
                bullets: own.bullets.unwrap_or(self.editor_bullets),
                step: ListLook::STEP * self.editor_list_indent as f32 / 100.0,
                cross_out: own.cross_out.unwrap_or(self.editor_cross_out),
            },
        }
    }

    /// What the Plan view shows.
    pub fn plan_span(&self) -> crate::plan::Span {
        crate::plan::Span::from_id(&self.plan_span)
    }

    /// The settings as saved: `task_view` names the task view.
    pub fn for_disk(&self) -> std::borrow::Cow<'_, Settings> {
        if self.task_view == self.view.id() {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut s = self.clone();
        s.task_view = self.view.id().to_owned();
        std::borrow::Cow::Owned(s)
    }

    /// The daily notes notebook: the chosen name, or "Daily" when it can't
    /// be a notebook (see [`clean_notebook_name`]).
    pub fn daily_notebook(&self) -> String {
        clean_notebook_name(&self.daily_notebook).unwrap_or_else(|| DEFAULT_DAILY_NOTEBOOK.to_owned())
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::Dark,
            zoom: 1.0,
            tool_tips: true,
            tooltip_delay_ms: 500,
            view: ViewMode::List,
            sort: SortBy::Manual,
            startup_list: Smart::Today,
            sidebar_list_folders: true,
            compact_task_rows: false,
            show_task_tags: true,
            show_completed: true,
            week_starts_monday: true,
            auto_urgent_days: 2,
            auto_archive_days: 30,
            notifications: true,
            legacy_reminder_min: None,
            reminder_snooze_min: 10,
            pomodoro_auto_start_breaks: true,
            pomodoro_auto_start_focus: false,
            pomodoro_work_min: 25,
            pomodoro_short_break_min: 5,
            pomodoro_long_break_min: 15,
            pomodoro_long_every: 4,
            editor_show_toolbar: true,
            editor_show_word_count: true,
            editor_continue_lists: true,
            editor_show_outline: true,
            editor_markdown: false,
            editor_font_size: 16.0,
            editor_max_width: 760.0,
            note_zoom: 1.0,
            note_margins: page::Margins::NORMAL,
            paper_margins: page::PaperMargins::NORMAL,
            editor_show_zoom: true,
            note_zoom_pointer: true,
            link_suggestions: true,
            link_suggestion_rows: 8,
            link_auto_update: true,
            editor_show_backlinks: true,
            editor_notebook_paper: false,
            editor_bullets: Bullets::default(),
            editor_list_indent: 100,
            editor_cross_out: true,
            spell_check: true,
            autosave_secs: 1.0,
            fonts: FontSettings::default(),
            legacy_system_fonts: None,
            accent: [94, 129, 244],
            sidebar_width: 230.0,
            split_ratio: 0.5,
            split_opens: SplitOpens::Last.id().to_owned(),
            standard_title_bar: false,
            app_icon: crate::app_icon::DEFAULT.to_owned(),
            tasks_section: true,
            notes_section: true,
            calendar_section: true,
            calendar_view: CalendarView::Week,
            calendar_day_start: 8,
            calendar_hour_height: 48.0,
            calendar_weekends: true,
            calendar_event_minutes: 60,
            calendar_alert_min: None,
            task_sidebar: Default::default(),
            note_sidebar: Default::default(),
            note_toolbar: crate::customize::default_tools(),
            toolbar_version: crate::customize::TOOLBAR_VERSION,
            image_storage: ImageStorage::NoteFolder,
            image_folder: DEFAULT_IMAGE_FOLDER.to_owned(),
            file_names: Default::default(),
            image_display: ImageDisplay::Inline,
            image_width: 100,
            image_max_height: 480.0,
            image_beside: true,
            image_place: ImagePlace::OwnLine,
            image_mouse: true,
            format_toolbars: Default::default(),
            note_format: crate::notes::format::Kind::Markdown.id().to_owned(),
            markdown_in_text: false,
            shortcuts: Default::default(),
            mcp: McpSettings::default(),
            check_for_updates: false,
            update_checked_on: None,
            startup_section: StartSection::Tasks.id().to_owned(),
            last_section: StartSection::Tasks.id().to_owned(),
            resume: None,
            clock_24h: false,
            reduce_motion: false,
            smooth_scrolling: true,
            wheel_speed: 100.0,
            trackpad_speed: 100.0,
            toast_secs: 4.5,
            top_bar: TopBar::default(),
            focus_timer: true,
            task_details: TaskDetails::default(),
            board_group: "status".to_owned(),
            daily_notebook: DEFAULT_DAILY_NOTEBOOK.to_owned(),
            daily_note_tasks: true,
            notes_rescan_secs: NOTES_RESCAN_QUICK,
            trash_retention_days: 0,
            pomodoro_show_seconds: true,
            pomodoro_show_task: true,
            pomodoro_count_sessions: true,
            pomodoro_notify: true,
            light_theme: crate::theme::DEFAULT_LIGHT.to_owned(),
            dark_theme: crate::theme::DEFAULT_DARK.to_owned(),
            theme_colors: Default::default(),
            corner_radius: 6.0,
            density: crate::theme::Density::Comfortable.id().to_owned(),
            update_frequency: "daily".to_owned(),
            update_weekday: 0,
            update_hour: None,
            backup_before_update: true,
            backup_folder: String::new(),
            task_view: ViewMode::List.id().to_owned(),
            plan_span: crate::plan::Span::Day.id().to_owned(),
            plan_tray: true,
            completed_open: false,
            due_start: DueStart::FromNow.id().to_owned(),
            due_after_min: 60,
            due_at_min: 17 * 60,
            task_reminder_min: Some(10),
            day_reminder_days: Some(0),
            day_reminder_hour: 9,
            new_task_details: true,
            editor_select_line_first: false,
            editor_align_columns: true,
            editor_format_as_you_type: true,
            editor_format_word: true,
            text_highlighting: true,
            note_equations: true,
            equation_preview: true,
            editor_paste_plain: false,
            clear_headings: true,
            clear_lists: false,
            clear_links: false,
            paint_lines: true,
            caret: Default::default(),
            note_counts: Default::default(),
            count_selection: true,
            count_markup: false,
            reading_wpm: 240,
            code_blocks: CodeBlocks::default(),
            drawing: DrawingSettings::default(),
            vim_mode: false,
            vim_start_insert: false,
            vim_escape: String::new(),
            vim_rows: false,
            vim_clipboard: false,
            vim_ctrl_keys: true,
            task_home: Default::default(),
            calendar_home: Default::default(),
            note_home: Default::default(),
            startup_task_home: false,
            calendar_at_home: false,
            command_bar: Default::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// All task data. Serialised as one JSON document (`tasks.json`).
/// An automatic note name and the file it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AutoName {
    /// The first-line text the filename was made from.
    pub base: String,
    /// Content hash of the note as Magnetite last saved or opened it. A file
    /// with other content at the same path is not this note, so its record
    /// is dropped instead of renaming an unrelated file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<u64>,
}

impl AutoName {
    pub fn new(base: impl Into<String>, hash: Option<u64>) -> Self {
        Self { base: base.into(), hash }
    }
}

impl<'de> Deserialize<'de> for AutoName {
    /// Accepts the plain base name written by earlier builds.
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Base(String),
            Full {
                base: String,
                #[serde(default)]
                hash: Option<u64>,
            },
        }
        Ok(match Repr::deserialize(d)? {
            Repr::Base(base) => AutoName { base, hash: None },
            Repr::Full { base, hash } => AutoName { base, hash },
        })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TaskStore {
    #[serde(default = "one")]
    pub next_id: Id,
    #[serde(default)]
    pub folders: Vec<Folder>,
    #[serde(default)]
    pub lists: Vec<List>,
    /// Empty inbox supplied while all lists are archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_placeholder: Option<List>,
    /// Saved with a restore so a cleanup retry never overwrites later edits.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub pending_archive_cleanup: std::collections::BTreeSet<u64>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    /// Original creation days saved before an atomic edit replaces a note.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub note_created: std::collections::BTreeMap<String, NaiveDate>,
    /// First-line names assigned by the editor, keyed by note path. A missing
    /// entry means the filename belongs to the user (including older notes).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub auto_note_names: std::collections::BTreeMap<String, AutoName>,
    /// Where notes renamed from their first line went, keyed by their old
    /// path, so `[[Old name]]` links keep opening the note.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub note_aliases: std::collections::BTreeMap<String, String>,
    /// The order of tags in the sidebar, lowercase, where the user dragged
    /// them; other tags follow by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tag_order: Vec<String>,
    /// Colours the user gave tags, keyed by the lowercase name. A tag that
    /// isn't here has an automatic colour (`tag_color`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tag_colors: std::collections::BTreeMap<String, [u8; 3]>,
    /// Set by every mutation; cleared by the storage layer after a save.
    #[serde(skip)]
    pub dirty: bool,
    /// Deleted and restored since the last save, for the trash file.
    #[serde(skip)]
    pub trash: crate::trash::Queue,
}

fn one() -> Id {
    1
}

pub fn now() -> NaiveDateTime {
    // Second precision keeps the JSON short and comparisons stable.
    let n = Local::now().naive_local();
    n.with_nanosecond_trunc()
}

trait TruncNanos {
    fn with_nanosecond_trunc(self) -> Self;
}
impl TruncNanos for NaiveDateTime {
    fn with_nanosecond_trunc(self) -> Self {
        use chrono::Timelike;
        self.with_nanosecond(0).unwrap_or(self)
    }
}

/// The time `minutes` after midnight, no later than 23:59.
pub fn minute_of_day(minutes: u32) -> NaiveTime {
    let m = minutes.min(24 * 60 - 1);
    NaiveTime::from_hms_opt(m / 60, m % 60, 0).unwrap_or(NaiveTime::MIN)
}

pub fn today() -> NaiveDate {
    Local::now().date_naive()
}

impl TaskStore {
    /// A fresh store with a starter "Inbox" list.
    pub fn with_defaults() -> Self {
        let mut s = TaskStore { next_id: 1, ..Default::default() };
        let inbox = s.add_list("Inbox", None);
        s.lists.iter_mut().find(|l| l.id == inbox).unwrap().color = [120, 144, 156];
        s.dirty = true;
        s
    }

    pub fn alloc_id(&mut self) -> Id {
        // Guard against hand-edited files with a stale counter.
        let mut id = self.next_id.max(1);
        while self.task(id).is_some() || self.list(id).is_some() || self.folder(id).is_some() {
            id = id.wrapping_add(1).max(1);
        }
        self.next_id = id.wrapping_add(1).max(1);
        id
    }

    /// Repair invariants after loading (ids unique, references valid,
    /// at least one list, counter ahead of every id).
    pub fn normalize(&mut self) {
        let max_id = self
            .folders
            .iter()
            .map(|f| f.id)
            .chain(self.lists.iter().map(|l| l.id))
            // Folder ids too: a deleted folder's id is never given to another,
            // so an earlier version of a task can't lead into the wrong one.
            .chain(self.lists.iter().flat_map(|l| l.folders.iter().map(|f| f.id)))
            .chain(self.tasks.iter().filter_map(|t| t.folder))
            .chain(self.tasks.iter().map(|t| t.id))
            .max()
            .unwrap_or(0);
        if self.next_id <= max_id {
            self.next_id = max_id.wrapping_add(1).max(1);
        }
        // Dangling folder references -> top level.
        let folder_ids: Vec<Id> = self.folders.iter().map(|f| f.id).collect();
        for l in &mut self.lists {
            if l.folder.is_some_and(|f| !folder_ids.contains(&f)) {
                l.folder = None;
            }
        }
        if self.lists.is_empty() {
            self.add_list("Inbox", None);
        }
        // Orphan tasks -> first list (inbox).
        let inbox = self.inbox_id();
        let list_ids: Vec<Id> = self.lists.iter().map(|l| l.id).collect();
        for t in &mut self.tasks {
            if !list_ids.contains(&t.list) {
                t.list = inbox;
            }
        }
        // Folders the task's list doesn't have -> loose in the list.
        for t in self.tasks.iter_mut().filter(|t| t.folder.is_some()) {
            if !self.lists.iter().any(|l| l.id == t.list && t.folder.is_some_and(|f| l.task_folder(f).is_some())) {
                t.folder = None;
            }
        }
        // Duplicate task ids (hand edits / merges): re-number later copies.
        let mut used: std::collections::HashSet<_> = self.tasks.iter().map(|t| t.id)
            .chain(self.lists.iter().map(|l| l.id)).chain(self.folders.iter().map(|f| f.id)).collect();
        let mut seen = std::collections::HashSet::new();
        let mut next = self.next_id.max(1);
        for t in &mut self.tasks {
            if !seen.insert(t.id) {
                while !used.insert(next) { next = next.wrapping_add(1).max(1); }
                t.id = next;
                next = next.wrapping_add(1).max(1);
            }
        }
        self.next_id = next;
    }

    /// The list new tasks go to by default (lowest-ordered top-level list
    /// named "Inbox", else the first list).
    pub fn inbox_id(&self) -> Id {
        self.lists
            .iter()
            .find(|l| l.name.eq_ignore_ascii_case("inbox"))
            .or_else(|| self.lists.first())
            .map(|l| l.id)
            .unwrap_or(0)
    }

    // ----- folders -----------------------------------------------------

    pub fn add_folder(&mut self, name: &str) -> Id {
        let id = self.alloc_id();
        let order = self.folders.iter().map(|f| f.order).max().unwrap_or(0).saturating_add(1);
        self.folders.push(Folder { id, name: clean_name(name, "Folder"), collapsed: false, order });
        self.dirty = true;
        id
    }

    pub fn folder(&self, id: Id) -> Option<&Folder> {
        self.folders.iter().find(|f| f.id == id)
    }
    pub fn folder_mut(&mut self, id: Id) -> Option<&mut Folder> {
        self.dirty = true;
        self.folders.iter_mut().find(|f| f.id == id)
    }

    /// Delete a folder. Its lists move to the top level (nothing is lost).
    pub fn delete_folder(&mut self, id: Id) {
        self.folders.retain(|f| f.id != id);
        for l in &mut self.lists {
            if l.folder == Some(id) {
                l.folder = None;
            }
        }
        self.dirty = true;
    }

    pub fn folders_sorted(&self) -> Vec<&Folder> {
        let mut v: Vec<&Folder> = self.folders.iter().collect();
        v.sort_by_key(|f| (f.order, f.id));
        v
    }

    /// Put folder `id` at `at` among the folders, numbering them in order.
    /// Returns whether anything changed.
    pub fn place_folder(&mut self, id: Id, at: At<Id>) -> bool {
        if self.folder(id).is_none() {
            return false;
        }
        let now: Vec<Id> = self.folders_sorted().iter().map(|f| f.id).collect();
        let mut seq = now.clone();
        at.insert(&mut seq, id);
        if seq == now {
            return false;
        }
        for (i, fid) in seq.iter().enumerate() {
            if let Some(f) = self.folders.iter_mut().find(|f| f.id == *fid) {
                f.order = i as i64 + 1;
            }
        }
        self.dirty = true;
        true
    }

    /// Move a folder one place up (`dir` < 0) or down.
    pub fn move_folder(&mut self, id: Id, dir: i32) -> bool {
        let seq: Vec<Id> = self.folders_sorted().iter().map(|f| f.id).collect();
        At::step(&seq, &id, dir).is_some_and(|at| self.place_folder(id, at))
    }

    // ----- lists -------------------------------------------------------

    pub fn add_list(&mut self, name: &str, folder: Option<Id>) -> Id {
        let id = self.alloc_id();
        let order = self.lists.iter().map(|l| l.order).max().unwrap_or(0).saturating_add(1);
        let color = LIST_COLORS[(self.lists.len()) % LIST_COLORS.len()];
        self.lists.push(List { archive_identity: None, created: Some(Local::now().naive_local()), id, folder, name: clean_name(name, "List"), color, order, folders: Vec::new(), folders_collapsed: false, own: ListOwn::default() });
        self.dirty = true;
        id
    }

    pub fn list(&self, id: Id) -> Option<&List> {
        self.lists.iter().find(|l| l.id == id)
    }
    pub fn list_mut(&mut self, id: Id) -> Option<&mut List> {
        self.dirty = true;
        self.lists.iter_mut().find(|l| l.id == id)
    }

    /// Lists inside `folder` (or top-level lists for `None`), ordered.
    pub fn lists_in(&self, folder: Option<Id>) -> Vec<&List> {
        let mut v: Vec<&List> = self.lists.iter().filter(|l| l.folder == folder).collect();
        v.sort_by_key(|l| (l.order, l.id));
        v
    }

    /// Move a list and its tasks to the trash. Refuses to delete the last
    /// list. Returns the number of tasks removed.
    pub fn delete_list(&mut self, id: Id) -> usize {
        if self.lists.len() <= 1 {
            return 0;
        }
        let Some(pos) = self.lists.iter().position(|l| l.id == id) else { return 0 };
        let list = self.lists.remove(pos);
        let (gone, kept): (Vec<Task>, Vec<Task>) = std::mem::take(&mut self.tasks).into_iter().partition(|t| t.list == id);
        self.tasks = kept;
        let n = gone.len();
        self.trash.add(crate::trash::Item::list(self, list, gone));
        self.dirty = true;
        n
    }

    /// Once there is another list, take away the empty inbox that stood in
    /// while all of them were archived, unless it was used.
    pub fn drop_placeholder(&mut self) {
        if let Some(temp) = self.archive_placeholder.take() {
            if self.lists.len() > 1 && !self.tasks.iter().any(|t| t.list == temp.id) {
                self.lists.retain(|l| *l != temp);
            } else {
                self.archive_placeholder = Some(temp);
            }
        }
    }

    /// Put list `id` in `folder` (`None` = the top level) at `at` among the
    /// lists there, numbering them in order. Returns whether anything
    /// changed; a folder that doesn't exist changes nothing.
    pub fn place_list(&mut self, id: Id, folder: Option<Id>, at: At<Id>) -> bool {
        let Some(was_in) = self.list(id).map(|l| l.folder) else { return false };
        if folder.is_some_and(|f| self.folder(f).is_none()) {
            return false;
        }
        let now: Vec<Id> = self.lists_in(folder).iter().map(|l| l.id).collect();
        let mut seq = now.clone();
        at.insert(&mut seq, id);
        if was_in == folder && seq == now {
            return false;
        }
        for (i, lid) in seq.iter().enumerate() {
            if let Some(l) = self.lists.iter_mut().find(|l| l.id == *lid) {
                l.folder = folder;
                l.order = i as i64 + 1;
            }
        }
        self.dirty = true;
        true
    }

    /// Move a list one place up (`dir` < 0) or down among the lists of its
    /// folder.
    pub fn move_list(&mut self, id: Id, dir: i32) -> bool {
        let Some(folder) = self.list(id).map(|l| l.folder) else { return false };
        let seq: Vec<Id> = self.lists_in(folder).iter().map(|l| l.id).collect();
        At::step(&seq, &id, dir).is_some_and(|at| self.place_list(id, folder, at))
    }

    // ----- folders inside a list ---------------------------------------

    /// Add a folder at the end of `list`'s; `None` if there is no such list.
    pub fn add_task_folder(&mut self, list: Id, name: &str) -> Option<Id> {
        self.list(list)?;
        let id = self.alloc_id();
        let l = self.list_mut(list)?;
        l.folders.push(TaskFolder { id, name: clean_name(name, "Folder") });
        // Show where it went.
        l.folders_collapsed = false;
        Some(id)
    }

    pub fn task_folder(&self, list: Id, id: Id) -> Option<&TaskFolder> {
        self.list(list)?.task_folder(id)
    }

    pub fn rename_task_folder(&mut self, list: Id, id: Id, name: &str) {
        if let Some(f) = self.list_mut(list).and_then(|l| l.folders.iter_mut().find(|f| f.id == id)) {
            f.name = clean_name(name, &f.name);
        }
    }

    /// Delete a folder of `list`. Its tasks stay in the list, loose (nothing
    /// is lost).
    pub fn delete_task_folder(&mut self, list: Id, id: Id) {
        let Some(l) = self.list_mut(list) else { return };
        l.folders.retain(|f| f.id != id);
        for t in self.tasks.iter_mut().filter(|t| t.list == list && t.folder == Some(id)) {
            t.folder = None;
        }
    }

    /// Put folder `id` of `list` at `at` among that list's folders. Returns
    /// whether anything changed.
    pub fn place_task_folder(&mut self, list: Id, id: Id, at: At<Id>) -> bool {
        let Some(l) = self.lists.iter_mut().find(|l| l.id == list) else { return false };
        let now: Vec<Id> = l.folders.iter().map(|f| f.id).collect();
        if !now.contains(&id) {
            return false;
        }
        let mut seq = now.clone();
        at.insert(&mut seq, id);
        if seq == now {
            return false;
        }
        l.folders.sort_by_key(|f| seq.iter().position(|x| *x == f.id));
        self.dirty = true;
        true
    }

    /// Move a folder one place up (`dir` < 0) or down in its list.
    pub fn move_task_folder(&mut self, list: Id, id: Id, dir: i32) -> bool {
        let Some(l) = self.list(list) else { return false };
        let seq: Vec<Id> = l.folders.iter().map(|f| f.id).collect();
        At::step(&seq, &id, dir).is_some_and(|at| self.place_task_folder(list, id, at))
    }

    /// `place` if it exists; loose in the list when the folder doesn't.
    pub fn valid_place(&self, place: TaskPlace) -> TaskPlace {
        TaskPlace { folder: place.folder.filter(|f| self.task_folder(place.list, *f).is_some()), ..place }
    }

    /// "AP Calc", or "AP Calc / Tests" for a folder in it.
    pub fn place_name(&self, place: TaskPlace) -> String {
        let Some(l) = self.list(place.list) else { return "List".to_owned() };
        match place.folder.and_then(|f| l.task_folder(f)) {
            Some(f) => format!("{} / {}", l.name, f.name),
            None => l.name.clone(),
        }
    }

    /// [`Self::place_name`] after the folder the list is in, if any.
    pub fn place_path(&self, place: TaskPlace) -> String {
        let name = self.place_name(place);
        match self.list(place.list).and_then(|l| l.folder).and_then(|f| self.folder(f)) {
            Some(f) => format!("{} / {name}", f.name),
            None => name,
        }
    }

    // ----- tags --------------------------------------------------------

    /// Sort the sidebar's tags (listed by name) in the order the user
    /// dragged them into; tags they never placed follow, by name.
    pub fn sort_tags<T>(&self, tags: &mut [(String, T)]) {
        if self.tag_order.is_empty() {
            return;
        }
        tags.sort_by_cached_key(|(name, _)| {
            let key = name.to_lowercase();
            self.tag_order.iter().position(|t| *t == key).unwrap_or(usize::MAX)
        });
    }

    /// Put `tag` at `at` among the sidebar's tags and keep that order.
    /// Tags no task has any more are forgotten. Returns whether anything
    /// changed.
    pub fn place_tag(&mut self, tag: &str, at: At<String>) -> bool {
        let mut shown: Vec<(String, ())> = self.all_tags().into_iter().map(|t| (t, ())).collect();
        self.sort_tags(&mut shown);
        let lower = |t: &str| t.to_lowercase();
        let tag = lower(tag);
        if !shown.iter().any(|(t, _)| lower(t) == tag) {
            return false;
        }
        let mut seq: Vec<String> = shown.iter().map(|(t, _)| lower(t)).collect();
        let at = match at {
            At::Before(t) => At::Before(lower(&t)),
            At::After(t) => At::After(lower(&t)),
            other => other,
        };
        let now = seq.clone();
        at.insert(&mut seq, tag);
        if seq == now {
            return false;
        }
        self.tag_order = seq;
        self.dirty = true;
        true
    }

    /// Move a tag one place up (`dir` < 0) or down in the sidebar.
    pub fn move_tag(&mut self, tag: &str, dir: i32) -> bool {
        let seq: Vec<String> = self.tags_sorted().iter().map(|t| t.to_lowercase()).collect();
        At::step(&seq, &tag.to_lowercase(), dir).is_some_and(|at| self.place_tag(tag, at))
    }

    /// All distinct tags in the sidebar's order.
    pub fn tags_sorted(&self) -> Vec<String> {
        let mut tags: Vec<(String, ())> = self.all_tags().into_iter().map(|t| (t, ())).collect();
        self.sort_tags(&mut tags);
        tags.into_iter().map(|(t, ())| t).collect()
    }

    /// The colour of a tag: the one the user chose, else one picked from its
    /// name, so it is the same everywhere and at every launch.
    pub fn tag_color(&self, tag: &str) -> [u8; 3] {
        if self.tag_colors.is_empty() {
            return auto_tag_color(tag);
        }
        self.tag_colors.get(&tag.to_lowercase()).copied().unwrap_or_else(|| auto_tag_color(tag))
    }

    /// Give a tag a colour, or `None` for the automatic one. Colours of tags
    /// no task has any more are forgotten, like their place in the sidebar.
    pub fn set_tag_color(&mut self, tag: &str, color: Option<[u8; 3]>) {
        let key = tag.to_lowercase();
        let changed = match color {
            Some(c) => self.tag_colors.insert(key.clone(), c) != Some(c),
            None => self.tag_colors.remove(&key).is_some(),
        };
        if changed {
            let used: std::collections::HashSet<String> =
                self.tasks.iter().flat_map(|t| &t.tags).map(|t| t.to_lowercase()).collect();
            self.tag_colors.retain(|t, _| *t == key || used.contains(t));
            self.dirty = true;
        }
    }

    /// How many tasks have a tag, open and completed.
    pub fn tag_count(&self, tag: &str) -> usize {
        self.tasks.iter().filter(|t| t.has_tag(tag)).count()
    }

    /// Rename a tag on every task that has it. It keeps its colour and its
    /// place in the sidebar. When another tag already has the new name, the
    /// two become that one. Returns the new name, or `None` when nothing
    /// changed (an unusable name, the same name, or no such tag).
    pub fn rename_tag(&mut self, from: &str, to: &str) -> Option<String> {
        let mut to = clean_tag(to)?;
        let (old_key, new_key) = (from.to_lowercase(), to.to_lowercase());
        let merging = old_key != new_key;
        let existing = if merging { self.all_tags().into_iter().find(|t| tag_eq(t, &to)) } else { None };
        if let Some(name) = &existing {
            to.clone_from(name);
        }
        let color = self.tag_color(from);
        let mut changed = false;
        for t in &mut self.tasks {
            let Some(at) = t.tags.iter().position(|x| tag_eq(x, from)) else { continue };
            if t.tags[at] == to && t.tags.iter().filter(|x| tag_eq(x, from)).count() == 1 {
                continue;
            }
            t.tags.retain(|x| !tag_eq(x, from));
            if !t.has_tag(&to) {
                t.tags.insert(at.min(t.tags.len()), to.clone());
            }
            changed = true;
        }
        if !changed {
            return None;
        }
        self.dirty = true;
        if merging {
            self.tag_colors.remove(&old_key);
            if existing.is_some() {
                self.tag_order.retain(|t| *t != old_key);
            } else {
                // What a tag that is gone left under this name.
                self.tag_colors.remove(&new_key);
                self.tag_order.retain(|t| *t != new_key);
                if auto_tag_color(&to) != color {
                    self.tag_colors.insert(new_key.clone(), color);
                }
                if let Some(place) = self.tag_order.iter_mut().find(|t| **t == old_key) {
                    *place = new_key;
                }
            }
        }
        Some(to)
    }

    /// Take a tag off every task and forget it. The tasks stay. Returns how
    /// many tasks had it.
    pub fn delete_tag(&mut self, tag: &str) -> usize {
        let mut n = 0;
        for t in &mut self.tasks {
            let before = t.tags.len();
            t.tags.retain(|x| !tag_eq(x, tag));
            n += usize::from(t.tags.len() != before);
        }
        let key = tag.to_lowercase();
        self.tag_order.retain(|t| *t != key);
        self.tag_colors.remove(&key);
        self.dirty = true;
        n
    }

    // ----- tasks -------------------------------------------------------

    pub fn next_task_order(&self, list: Id) -> i64 {
        self.tasks.iter().filter(|t| t.list == list).map(|t| t.order).max().unwrap_or(0).saturating_add(1)
    }

    /// The order that puts a new task last in `list`. When the largest order
    /// is exhausted, the list is renumbered first so the task still sorts last.
    fn append_order(&mut self, list: Id) -> i64 {
        if self.tasks.iter().any(|t| t.list == list && t.order == i64::MAX) {
            let mut members: Vec<(i64, Id)> = self.tasks.iter().filter(|t| t.list == list).map(|t| (t.order, t.id)).collect();
            members.sort_unstable();
            for (rank, (_, id)) in members.into_iter().enumerate() {
                if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
                    t.order = rank as i64 + 1;
                }
            }
            self.dirty = true;
        }
        self.next_task_order(list)
    }

    /// A task moved between lists goes to the end of the destination's
    /// manual order, loose in it. In its own list it stays where it is.
    pub fn move_to_list(&mut self, id: Id, list: Id) -> bool {
        self.task(id).is_some_and(|t| t.list != list) && self.move_task(id, TaskPlace::list(list))
    }

    /// Move a task to `to`, at the end of that list's manual order. Returns
    /// whether it moved: not when it is there already, or `to` doesn't exist.
    pub fn move_task(&mut self, id: Id, to: TaskPlace) -> bool {
        if self.list(to.list).is_none() || self.valid_place(to) != to || self.task(id).is_none_or(|t| t.place() == to) {
            return false;
        }
        let order = self.append_order(to.list);
        if let Some(t) = self.task_mut(id) {
            t.list = to.list;
            t.folder = to.folder;
            t.order = order;
            return true;
        }
        false
    }

    /// Create a task at the end of `place`; returns its id.
    pub fn add_task_in(&mut self, place: TaskPlace, title: &str) -> Id {
        let folder = self.valid_place(place).folder;
        let id = self.add_task(place.list, title);
        if let Some(t) = self.task_mut(id) {
            t.folder = folder;
        }
        id
    }

    /// Create a task at the end of `list`, loose in it; returns its id.
    pub fn add_task(&mut self, list: Id, title: &str) -> Id {
        let id = self.alloc_id();
        let order = self.append_order(list);
        let mut t = Task::new(id, list, title.trim());
        t.order = order;
        self.tasks.push(t);
        self.dirty = true;
        id
    }

    /// Insert a fully-built task (id is re-allocated); returns the new id.
    pub fn insert_task(&mut self, mut task: Task) -> Id {
        task.id = self.alloc_id();
        if self.list(task.list).is_none() {
            task.list = self.inbox_id();
        }
        task.folder = self.valid_place(task.place()).folder;
        if task.order == 0 {
            task.order = self.append_order(task.list);
        }
        let id = task.id;
        self.tasks.push(task);
        self.dirty = true;
        id
    }

    pub fn task(&self, id: Id) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    /// Mutable access; marks the store dirty.
    pub fn task_mut(&mut self, id: Id) -> Option<&mut Task> {
        self.dirty = true;
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    /// Move a task to the trash; returns what it was.
    pub fn delete_task(&mut self, id: Id) -> Option<Task> {
        let pos = self.tasks.iter().position(|t| t.id == id)?;
        self.dirty = true;
        let task = self.tasks.remove(pos);
        self.trash.add(crate::trash::Item::task(self, task.clone()));
        Some(task)
    }

    pub fn duplicate_task(&mut self, id: Id) -> Option<Id> {
        let mut t = self.task(id)?.clone();
        t.title.push_str(" (copy)");
        t.restored_from = None;
        t.keep_completed = None;
        t.created = now();
        t.completed = None;
        t.status = if t.status == Status::Done { Status::Todo } else { t.status };
        t.snoozed_until = None;
        if t.auto_reminder.is_some() {
            // Worked out again for the copy.
            t.set_reminder(ReminderChoice::Automatic);
        }
        t.reminder_fired = t.reminder.is_some_and(|at| at <= t.created);
        t.order = t.order.saturating_add(1);
        Some(self.insert_task(t))
    }

    /// Set a task's status, handling completion bookkeeping and recurrence.
    /// Completing a recurring task rolls it forward to its next occurrence
    /// instead of marking it done. Returns `true` if it was rolled forward.
    pub fn set_status(&mut self, id: Id, status: Status) -> bool {
        let Some(t) = self.task_mut(id) else { return false };
        if status != t.status { t.keep_completed = None; }
        if status == Status::Done && t.status != Status::Done {
            t.snoozed_until = None;
            if let Some(next) = t.recurrence.and_then(|rule| rule.next_on_completion(t.due, today())) {
                let shift = t.due.map(|d| next - d);
                t.due = Some(next);
                if let (Some(shift), Some(rem)) = (shift, t.reminder) {
                    t.reminder = rem.checked_add_signed(shift);
                    t.reminder_fired = false;
                }
                if let (Some(shift), Some(st)) = (shift, t.start) {
                    t.start = st.checked_add_signed(shift);
                }
                for s in &mut t.subtasks {
                    s.done = false;
                }
                t.completions = t.completions.saturating_add(1);
                t.status = Status::Todo;
                t.completed = None;
                return true;
            }
            t.completed = Some(now());
            t.completions = t.completions.saturating_add(1);
        } else if status != Status::Done {
            t.completed = None;
        }
        t.status = status;
        false
    }

    /// Toggle done/undone. Returns `true` if a recurring task rolled forward.
    pub fn toggle_done(&mut self, id: Id) -> bool {
        let Some(done) = self.task(id).map(|t| t.is_done()) else { return false };
        self.set_status(id, if done { Status::Todo } else { Status::Done })
    }

    /// Move `id` so it sits immediately before `before` (or at the end of
    /// its list when `before` is `None`). Re-numbers orders densely.
    pub fn reorder(&mut self, id: Id, before: Option<Id>) {
        let Some(list) = self.task(id).map(|t| t.list) else { return };
        let mut ids: Vec<(i64, Id)> =
            self.tasks.iter().filter(|t| t.list == list && t.id != id).map(|t| (t.order, t.id)).collect();
        ids.sort();
        let mut seq: Vec<Id> = ids.into_iter().map(|(_, i)| i).collect();
        let pos = before.and_then(|b| seq.iter().position(|&x| x == b)).unwrap_or(seq.len());
        seq.insert(pos, id);
        for (i, tid) in seq.iter().enumerate() {
            if let Some(t) = self.tasks.iter_mut().find(|t| t.id == *tid) {
                t.order = i as i64 + 1;
            }
        }
        self.dirty = true;
    }

    /// The tasks of `list` in the user's own order (sort by Manual).
    pub fn in_order(&self, list: Id) -> Vec<Id> {
        let mut ids: Vec<(i64, Id)> = self.tasks.iter().filter(|t| t.list == list).map(|t| (t.order, t.id)).collect();
        ids.sort_unstable();
        ids.into_iter().map(|(_, id)| id).collect()
    }

    /// Number the tasks in `seq` as they come in it.
    pub fn set_order(&mut self, seq: &[Id]) {
        let at: std::collections::HashMap<Id, i64> = seq.iter().zip(1..).map(|(id, n)| (*id, n)).collect();
        for t in &mut self.tasks {
            if let Some(n) = at.get(&t.id) {
                t.order = *n;
            }
        }
        self.dirty = true;
    }

    /// All distinct tags, sorted.
    pub fn all_tags(&self) -> Vec<String> {
        let mut v: Vec<String> = self.tasks.iter().flat_map(|t| t.tags.iter().cloned()).collect();
        v.sort_by_cached_key(|a| a.to_lowercase());
        v.dedup_by(|a, b| tag_eq(a, b));
        v
    }

    pub fn archivable(days: u32, now: NaiveDateTime) -> impl Fn(&Task) -> bool {
        let cutoff = now.checked_sub_signed(Duration::days(i64::from(days)));
        move |t| days > 0 && t.is_done() && t.keep_completed != t.completed
            && t.completed.zip(cutoff).is_some_and(|(c, cutoff)| c < cutoff)
    }

    /// Remove completed tasks finished more than `days` ago.
    /// Returns them so the caller can append them to the archive file.
    pub fn take_archivable(&mut self, days: u32, now: NaiveDateTime) -> Vec<Task> {
        if days == 0 {
            return Vec::new();
        }
        let eligible = Self::archivable(days, now);
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.tasks.len() {
            let t = &self.tasks[i];
            if eligible(t) {
                out.push(self.tasks.swap_remove(i));
            } else {
                i += 1;
            }
        }
        if !out.is_empty() {
            self.dirty = true;
            // swap_remove scrambles Vec order; restore a stable order so the
            // saved file diff stays small.
            self.tasks.sort_by_key(|t| t.id);
        }
        out
    }
}

/// Tag identity is case-insensitive across input, navigation and task details.
pub fn tag_eq(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

/// Longest tag, in characters.
pub const MAX_TAG_CHARS: usize = 40;

/// Normalise a typed tag: trim, strip leading '#', drop control characters,
/// collapse inner whitespace and cap the length. `None` when nothing is left.
pub fn clean_tag(s: &str) -> Option<String> {
    let s = s.trim().trim_start_matches('#').trim();
    let mut out = String::with_capacity(s.len());
    let mut chars = 0usize;
    let mut pending_space = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            pending_space = chars > 0;
            continue;
        }
        // The space before `c` needs room too.
        if chars + usize::from(pending_space) >= MAX_TAG_CHARS {
            break;
        }
        if pending_space {
            out.push(' ');
            chars += 1;
            pending_space = false;
        }
        out.push(c);
        chars += 1;
    }
    let out = out.trim_end().to_string();
    (!out.is_empty()).then_some(out)
}

/// The colour of a tag the user gave none: picked from its name, in any case.
fn auto_tag_color(tag: &str) -> [u8; 3] {
    let mut h: u32 = 0x811c_9dc5;
    // Lowercased whole, as `tag_eq` does: some letters depend on their place.
    for b in tag.to_lowercase().bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    // Not the grey at the end, which would read as no colour.
    LIST_COLORS[((h ^ (h >> 16)) as usize) % (LIST_COLORS.len() - 1)]
}

/// Trim and fall back to a default for empty names; strip newlines.
pub fn clean_name(name: &str, fallback: &str) -> String {
    let s: String = name.chars().filter(|c| !c.is_control()).collect();
    let s = s.trim();
    if s.is_empty() { fallback.to_string() } else { s.to_string() }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lists_own_settings_never_make_the_tasks_unreadable() {
        let read = |json: &str| serde_json::from_str::<List>(json).unwrap();
        let old = read(r#"{"id":1,"name":"A"}"#);
        assert!(old.own.is_empty() && !serde_json::to_string(&old).unwrap().contains("own"));
        let own = ListOwn { view: Some(ViewMode::Plan), sort: Some(SortBy::Due), ..Default::default() };
        let list = List { own, ..old };
        assert_eq!(read(&serde_json::to_string(&list).unwrap()).own, own);
        let newer = read(r#"{"id":1,"name":"A","own":{"view":"Timeline","sort":"Due","compact_rows":3,"later":true}}"#);
        assert_eq!(newer.own, ListOwn { sort: Some(SortBy::Due), ..Default::default() });
        for own in ["null", "3", r#""List""#, "[1]"] {
            assert!(read(&format!(r#"{{"id":1,"name":"A","own":{own}}}"#)).own.is_empty(), "{own}");
        }
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn add_months_clamps() {
        assert_eq!(add_months(d(2025, 1, 31), 1), d(2025, 2, 28));
        assert_eq!(add_months(d(2024, 1, 31), 1), d(2024, 2, 29));
        assert_eq!(add_months(d(2025, 11, 15), 3), d(2026, 2, 15));
        assert_eq!(add_months(d(2025, 3, 31), -1), d(2025, 2, 28));
    }

    #[test]
    fn weekly_with_weekdays() {
        // Mon/Wed/Fri. 2026-11-16 is a Monday.
        let r = Recurrence { every: 1, unit: RecurUnit::Week, weekdays: 0b10101, from_completion: false };
        assert_eq!(r.next_after(d(2026, 11, 16)), d(2026, 11, 18));
        assert_eq!(r.next_after(d(2026, 11, 18)), d(2026, 11, 20));
        assert_eq!(r.next_after(d(2026, 11, 20)), d(2026, 11, 23));
        // Every 2 weeks on Monday from a Monday.
        let r2 = Recurrence { every: 2, unit: RecurUnit::Week, weekdays: 0b1, from_completion: false };
        assert_eq!(r2.next_after(d(2026, 11, 16)), d(2026, 11, 30));
        // From a Sunday, next Monday is in the following week (+1 week skip for every=2).
        assert_eq!(r2.next_after(d(2026, 11, 22)), d(2026, 11, 30));
    }

    #[test]
    fn catch_up_preserves_weekday_masks_and_month_end_clamping() {
        let base = d(1996, 1, 31);
        let through = d(2026, 12, 31);
        let rules = [
            Recurrence::simple(8, RecurUnit::Day),
            Recurrence { weekdays: 0b1000101, ..Recurrence::simple(3, RecurUnit::Week) },
            Recurrence::simple(1, RecurUnit::Month),
            Recurrence::simple(5, RecurUnit::Month),
            Recurrence::simple(2, RecurUnit::Year),
        ];
        for rule in rules {
            let mut expected = rule.next_after(base);
            let mut target = base;
            while target <= through {
                while expected < target {
                    expected = rule.next_after(expected);
                }
                assert_eq!(rule.next_on_completion(Some(base), target), Some(expected), "{rule:?} on {target}");
                target += Duration::days(11);
            }
        }
    }

    #[test]
    fn ancient_recurrences_and_last_representable_due_date() {
        let reference = d(2026, 11, 24);
        let monthly = Recurrence::simple(1, RecurUnit::Month);
        let daily = Recurrence::simple(1, RecurUnit::Day);
        let leap_years = Recurrence::simple(4, RecurUnit::Year);
        assert_eq!(daily.next_on_completion(Some(NaiveDate::MIN), reference), Some(reference));
        assert_eq!(monthly.next_on_completion(Some(d(-100_000, 1, 31)), reference), Some(d(2026, 11, 28)));
        assert_eq!(leap_years.next_on_completion(Some(d(-100_000, 2, 29)), reference), Some(d(2028, 2, 28)));

        assert_eq!(daily.next_on_completion(NaiveDate::MAX.pred_opt(), NaiveDate::MAX), Some(NaiveDate::MAX));
        assert_eq!(daily.next_on_completion(Some(NaiveDate::MAX), NaiveDate::MAX), None);
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Last occurrence");
        let task = store.task_mut(id).unwrap();
        task.due = Some(NaiveDate::MAX);
        task.recurrence = Some(monthly);
        assert!(!store.toggle_done(id));
        assert!(store.task(id).unwrap().is_done());
    }

    #[test]
    fn recurring_completion_rolls_forward() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let id = s.add_task(inbox, "Water plants");
        let far = today() + Duration::days(10);
        {
            let t = s.task_mut(id).unwrap();
            t.due = Some(far);
            t.recurrence = Some(Recurrence::simple(1, RecurUnit::Week));
            t.subtasks.push(Subtask { title: "a".into(), done: true });
        }
        assert!(s.toggle_done(id));
        let t = s.task(id).unwrap();
        assert_eq!(t.status, Status::Todo);
        assert_eq!(t.due, Some(far + Duration::weeks(1)));
        assert!(!t.subtasks[0].done);
        assert_eq!(t.completions, 1);
    }

    #[test]
    fn normalize_repairs() {
        let mut s = TaskStore::default();
        s.tasks.push(Task::new(5, 99, "orphan"));
        s.tasks.push(Task::new(5, 99, "dup"));
        s.normalize();
        assert_eq!(s.lists.len(), 1);
        assert!(s.tasks.iter().all(|t| t.list == s.lists[0].id));
        assert_ne!(s.tasks[0].id, s.tasks[1].id);
        assert!(s.next_id > s.tasks.iter().map(|t| t.id).max().unwrap());
    }

    #[test]
    fn reorder_and_archive() {
        let mut s = TaskStore::with_defaults();
        let l = s.inbox_id();
        let a = s.add_task(l, "a");
        let b = s.add_task(l, "b");
        let c = s.add_task(l, "c");
        s.reorder(c, Some(a));
        let mut v: Vec<&Task> = s.tasks.iter().collect();
        v.sort_by_key(|t| t.order);
        assert_eq!(v.iter().map(|t| t.id).collect::<Vec<_>>(), vec![c, a, b]);
        s.set_status(a, Status::Done);
        s.task_mut(a).unwrap().completed = Some(now() - Duration::days(40));
        let arch = s.take_archivable(30, now());
        assert_eq!(arch.len(), 1);
        assert!(s.task(a).is_none());
    }

    #[test]
    fn a_file_without_folders_in_lists_loads_and_saves_as_it_was() {
        let old = r#"{"tasks":[{"id":3,"title":"Read","list":1,"order":0,"created":"2026-01-05T09:00:00"}],"lists":[{"id":1,"name":"Inbox","color":[1,2,3]}],"folders":[],"next_id":4}"#;
        let mut s: TaskStore = serde_json::from_str(old).unwrap();
        s.normalize();
        assert!(s.lists[0].folders.is_empty() && s.tasks[0].folder.is_none());
        let saved: serde_json::Value = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(saved["tasks"][0].get("folder").is_none());
        assert!(saved["lists"][0].get("folders").is_none() && saved["lists"][0].get("folders_collapsed").is_none());
    }

    #[test]
    fn folders_in_a_list_are_added_ordered_and_deleted_without_losing_tasks() {
        let mut s = TaskStore::with_defaults();
        let calc = s.add_list("AP Calc", None);
        let tests = s.add_task_folder(calc, " Tests ").unwrap();
        let homework = s.add_task_folder(calc, "Homework").unwrap();
        assert_eq!(s.add_task_folder(9999, "Nowhere"), None);
        let names = |s: &TaskStore| s.list(calc).unwrap().folders.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&s), ["Tests", "Homework"]);
        assert!(s.move_task_folder(calc, homework, -1));
        assert!(!s.move_task_folder(calc, homework, -1), "already first");
        assert_eq!(names(&s), ["Homework", "Tests"]);
        assert!(s.place_task_folder(calc, homework, At::After(tests)));
        s.rename_task_folder(calc, tests, "Exams");
        s.rename_task_folder(calc, homework, "  ");
        assert_eq!(names(&s), ["Exams", "Homework"]);

        let place = TaskPlace { list: calc, folder: Some(tests) };
        let a = s.add_task_in(place, "Unit 1");
        let loose = s.add_task(calc, "Buy a calculator");
        assert_eq!(s.task(a).unwrap().place(), place);
        assert_eq!(s.task(loose).unwrap().folder, None);
        assert_eq!(s.place_name(place), "AP Calc / Exams");

        // Moves: into a folder, to its own place, to one that isn't there.
        assert!(s.move_task(loose, place));
        assert!(!s.move_task(loose, place));
        assert!(!s.move_task(loose, TaskPlace { list: s.inbox_id(), folder: Some(tests) }));
        // Another list has other folders; its own list leaves it be.
        assert!(!s.move_to_list(a, calc));
        assert_eq!(s.task(a).unwrap().folder, Some(tests));
        assert!(s.move_to_list(loose, s.inbox_id()));
        assert_eq!(s.task(loose).unwrap().folder, None);

        // It survives a save and a reload.
        let mut again: TaskStore = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        again.normalize();
        assert_eq!((names(&again), again.task(a).unwrap().place()), (names(&s), place));

        s.delete_task_folder(calc, tests);
        assert_eq!(names(&s), ["Homework"]);
        assert_eq!(s.task(a).unwrap().place(), TaskPlace::list(calc));
    }

    #[test]
    fn a_task_in_a_missing_folder_is_loose_and_folder_ids_are_not_reused() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let folder = s.add_task_folder(inbox, "Tests").unwrap();
        let other = s.add_list("Other", None);
        let id = s.add_task(other, "x");
        s.task_mut(id).unwrap().folder = Some(folder);
        s.next_id = 1;
        s.normalize();
        assert_eq!(s.task(id).unwrap().folder, None, "the folder is another list's");
        assert!(s.alloc_id() > folder);
    }

    #[test]
    fn a_repeating_task_and_a_copy_stay_in_the_folder() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let folder = s.add_task_folder(inbox, "Homework").unwrap();
        let id = s.add_task_in(TaskPlace { list: inbox, folder: Some(folder) }, "Worksheet");
        let t = s.task_mut(id).unwrap();
        t.due = Some(today());
        t.recurrence = Some(Recurrence::simple(1, RecurUnit::Week));
        s.toggle_done(id);
        assert!(s.tasks.iter().all(|t| t.folder == Some(folder)));
        let copy = s.insert_task(Task { id: 0, ..s.task(id).unwrap().clone() });
        assert_eq!(s.task(copy).unwrap().folder, Some(folder));
    }

    fn list_order(s: &TaskStore, folder: Option<Id>) -> Vec<Id> {
        s.lists_in(folder).iter().map(|l| l.id).collect()
    }

    #[test]
    fn lists_are_placed_among_their_folder_and_moved_between_folders() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let a = s.add_list("A", None);
        let b = s.add_list("B", None);
        let f = s.add_folder("School");
        let g = s.add_folder("Work");
        let c = s.add_list("C", Some(f));
        s.dirty = false;
        // Above another top-level list.
        assert!(s.place_list(b, None, At::Before(inbox)));
        assert_eq!(list_order(&s, None), vec![b, inbox, a]);
        assert!(s.dirty);
        // After a list in a folder: it moves into that folder.
        assert!(s.place_list(a, Some(f), At::After(c)));
        assert_eq!(list_order(&s, None), vec![b, inbox]);
        assert_eq!(list_order(&s, Some(f)), vec![c, a]);
        // Into a folder at its end, and back to the top level at the start.
        assert!(s.place_list(c, Some(g), At::End));
        assert_eq!(list_order(&s, Some(g)), vec![c]);
        assert!(s.place_list(c, None, At::Start));
        assert_eq!(list_order(&s, None), vec![c, b, inbox]);
        // Where it already is: nothing changes.
        s.dirty = false;
        assert!(!s.place_list(c, None, At::Before(b)));
        assert!(!s.dirty);
        // Unknown list or folder: nothing changes.
        assert!(!s.place_list(9999, None, At::Start));
        assert!(!s.place_list(c, Some(9999), At::Start));
        assert_eq!(s.list(c).unwrap().folder, None);
        // The inbox stays the default list wherever it is.
        assert_eq!(s.inbox_id(), inbox);
    }

    #[test]
    fn move_list_steps_within_its_folder_only() {
        let mut s = TaskStore::with_defaults();
        let inbox = s.inbox_id();
        let a = s.add_list("A", None);
        let f = s.add_folder("F");
        let c = s.add_list("C", Some(f));
        assert!(s.move_list(a, -1));
        assert_eq!(list_order(&s, None), vec![a, inbox]);
        assert!(!s.move_list(a, -1), "already first");
        assert!(s.move_list(a, 1));
        assert!(!s.move_list(a, 1), "already last");
        assert!(!s.move_list(c, -1) && !s.move_list(c, 1), "alone in its folder");
        assert_eq!(s.list(c).unwrap().folder, Some(f));
    }

    #[test]
    fn folders_are_placed_and_moved() {
        let mut s = TaskStore::with_defaults();
        let f = s.add_folder("F");
        let g = s.add_folder("G");
        let h = s.add_folder("H");
        let order = |s: &TaskStore| s.folders_sorted().iter().map(|f| f.id).collect::<Vec<_>>();
        assert!(s.place_folder(h, At::Before(f)));
        assert_eq!(order(&s), vec![h, f, g]);
        assert!(s.place_folder(h, At::After(g)));
        assert_eq!(order(&s), vec![f, g, h]);
        assert!(!s.place_folder(h, At::End));
        assert!(s.move_folder(f, 1));
        assert_eq!(order(&s), vec![g, f, h]);
        assert!(!s.move_folder(g, -1));
        assert!(!s.place_folder(9999, At::Start));
        // Saved and read back in the new order.
        let back: TaskStore = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(order(&back), vec![g, f, h]);
    }

    #[test]
    fn tags_keep_the_order_they_were_dragged_into() {
        let mut s = TaskStore::with_defaults();
        let l = s.inbox_id();
        for (title, tag) in [("a", "home"), ("b", "Work"), ("c", "errands")] {
            let id = s.add_task(l, title);
            s.task_mut(id).unwrap().tags = vec![tag.to_owned()];
        }
        let shown = |s: &TaskStore| {
            let mut tags: Vec<(String, ())> = s.all_tags().into_iter().map(|t| (t, ())).collect();
            s.sort_tags(&mut tags);
            tags.into_iter().map(|(t, _)| t).collect::<Vec<_>>()
        };
        assert_eq!(shown(&s), ["errands", "home", "Work"]);
        // Dropped where it already is: nothing is saved.
        assert!(!s.place_tag("home", At::After("errands".into())));
        assert!(s.tag_order.is_empty());
        assert!(s.place_tag("WORK", At::Before("errands".into())));
        assert_eq!(shown(&s), ["Work", "errands", "home"]);
        assert_eq!(s.tag_order, ["work", "errands", "home"]);
        // A new tag goes after the placed ones; a tag nobody uses can't be placed.
        let id = s.add_task(l, "d");
        s.task_mut(id).unwrap().tags = vec!["art".to_owned()];
        assert_eq!(shown(&s), ["Work", "errands", "home", "art"]);
        assert!(!s.place_tag("nope", At::Start));
        // Older files without an order still load, and an empty one isn't written.
        let back: TaskStore = serde_json::from_str(r#"{"lists":[{"id":1,"name":"Inbox"}]}"#).unwrap();
        assert!(back.tag_order.is_empty());
        assert!(!serde_json::to_string(&back).unwrap().contains("tag_order"));
    }

    #[test]
    fn at_inserts_and_steps() {
        let mut v = vec![1, 2, 3];
        At::Before(1).insert(&mut v, 3);
        assert_eq!(v, [3, 1, 2]);
        At::After(2).insert(&mut v, 3);
        assert_eq!(v, [1, 2, 3]);
        // Anchored on itself or on something missing: the end.
        At::Before(2).insert(&mut v, 2);
        assert_eq!(v, [1, 3, 2]);
        At::After(9).insert(&mut v, 1);
        assert_eq!(v, [3, 2, 1]);
        At::Start.insert(&mut v, 4);
        assert_eq!(v, [4, 3, 2, 1]);
        assert_eq!(At::step(&v, &3, -1), Some(At::Before(4)));
        assert_eq!(At::step(&v, &3, 1), Some(At::After(2)));
        assert_eq!(At::step(&v, &4, -1), None);
        assert_eq!(At::step(&v, &1, 1), None);
        assert_eq!(At::step(&v, &9, 1), None);
    }

    #[test]
    fn contains_ci_works() {
        assert!(contains_ci("Hello World", "world"));
        assert!(!contains_ci("Hello", "xyz"));
        assert!(contains_ci("Ünïcode Straße", "straße"));
    }

    #[test]
    fn json_roundtrip() {
        let mut s = TaskStore::with_defaults();
        let l = s.inbox_id();
        let id = s.add_task(l, "x");
        s.task_mut(id).unwrap().recurrence = Some(Recurrence::simple(2, RecurUnit::Day));
        let json = serde_json::to_string(&s).unwrap();
        let back: TaskStore = serde_json::from_str(&json).unwrap();
        assert_eq!(back.tasks, s.tasks);
        assert_eq!(back.lists, s.lists);
    }

    #[test]
    fn settings_from_older_versions_get_the_new_defaults() {
        // A settings file from before the Settings overhaul.
        let old: Settings = serde_json::from_str(r#"{"theme":"Light","compact_task_rows":true,"notifications":false}"#).unwrap();
        assert!(old.compact_task_rows && !old.notifications);
        let d = Settings::default();
        assert_eq!(old.startup_section, d.startup_section);
        assert_eq!((old.clock_24h, old.reduce_motion, old.focus_timer), (false, false, true));
        assert_eq!((old.wheel_glides(), old.scroll_speed(false), old.scroll_speed(true)), (true, 1.0, 1.0));
        assert_eq!(old.top_bar, TopBar::default());
        assert_eq!(old.task_details, TaskDetails::default());
        assert_eq!(old.board_group, "status");
        assert_eq!(old.daily_notebook(), "Daily");
        assert_eq!(old.trash_retention_days, 0);
        assert!(old.daily_note_tasks && old.pomodoro_show_seconds && old.pomodoro_show_task);
        assert!(old.pomodoro_count_sessions && old.pomodoro_notify);
        // Parts of a group that a file doesn't name are on.
        let partial: Settings = serde_json::from_str(r#"{"top_bar":{"search":false},"task_details":{"due":false}}"#).unwrap();
        assert_eq!(partial.top_bar, TopBar { search: false, ..TopBar::default() });
        assert_eq!(partial.task_details, TaskDetails { due: false, ..TaskDetails::default() });
        // And the overhaul's settings come back as saved.
        let mut s = Settings { clock_24h: true, focus_timer: false, ..Settings::default() };
        s.task_details.estimate = false;
        "notes".clone_into(&mut s.startup_section);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn a_due_time_starts_later_than_now() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        let next = day.succ_opt().unwrap();
        let hm = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        let at = |h, m, s| day.and_hms_opt(h, m, s).unwrap();
        let mut s = Settings::default();
        // An hour from now unless set otherwise, on any day.
        assert_eq!(s.default_due_time(day, at(14, 0, 0)), hm(15, 0));
        assert_eq!(s.default_due_time(next, at(14, 0, 0)), hm(15, 0));
        assert_eq!(s.default_due_time(day, at(14, 7, 0)), hm(15, 10));
        assert_eq!(s.default_due_time(day, at(14, 0, 59)), hm(15, 0));
        // Past midnight, the end of the day.
        assert_eq!(s.default_due_time(day, at(22, 58, 0)), hm(23, 59));
        assert_eq!(s.default_due_time(day, at(23, 30, 0)), hm(23, 59));
        s.due_after_min = 15;
        assert_eq!(s.default_due_time(day, at(14, 0, 0)), hm(14, 15));
        // A set time, until it has passed today.
        "set_time".clone_into(&mut s.due_start);
        assert_eq!(s.default_due_time(day, at(14, 0, 0)), hm(17, 0));
        assert_eq!(s.default_due_time(day, at(17, 0, 0)), hm(18, 0));
        assert_eq!(s.default_due_time(next, at(17, 0, 0)), hm(17, 0));
        // Hand-edited values.
        (s.due_at_min, s.due_after_min) = (u32::MAX, u32::MAX);
        assert_eq!(s.default_due_time(day, at(14, 0, 0)), hm(23, 59));
        "whenever".clone_into(&mut s.due_start);
        assert_eq!(s.default_due_time(day, at(0, 0, 0)), hm(23, 59));
        s.due_after_min = 0;
        // Never now, whatever the minute and the settings.
        for start in ["from_now", "set_time"] {
            start.clone_into(&mut s.due_start);
            for (after, fixed) in [(0, 0), (1, 540), (60, 1020), (1440, 1439)] {
                (s.due_after_min, s.due_at_min) = (after, fixed);
                for m in 0..24 * 60 - 1 {
                    let now = at(m / 60, m % 60, 30);
                    assert!(s.default_due_time(day, now) > now.time(), "{start} {after} {fixed} at {now}");
                    assert!(s.upcoming_reminder(day.and_time(NaiveTime::MIN), now) > now);
                }
            }
        }
        let last = at(23, 59, 30);
        assert!(s.upcoming_reminder(last, last) > last);
        assert_eq!(s.upcoming_reminder(next.and_time(hm(9, 0)), last), next.and_time(hm(9, 0)));
    }

    #[test]
    fn hand_edited_settings_fall_back_to_safe_values() {
        let s: Settings = serde_json::from_str(
            r#"{"startup_section":"elsewhere","wheel_speed":-50,"trackpad_speed":1e9,"toast_secs":100000,"notes_rescan_secs":0,"daily_notebook":"../../etc","board_group":"colour"}"#,
        )
        .unwrap();
        assert_eq!(s.start_section(), StartSection::Tasks);
        assert_eq!(s.toast_life(), std::time::Duration::from_secs(20));
        assert_eq!(s.notes_rescan(), std::time::Duration::from_secs(2));
        assert_eq!((s.scroll_speed(false), s.scroll_speed(true)), (0.25, 4.0));
        assert_eq!(s.daily_notebook(), "Daily");
        let short = Settings { toast_secs: 0.0, notes_rescan_secs: u32::MAX, ..Settings::default() };
        assert_eq!(short.toast_life(), std::time::Duration::from_secs(2));
        assert_eq!(short.notes_rescan(), std::time::Duration::from_secs(120));
        for (name, cleaned) in [
            ("Journal", Some("Journal")),
            ("  My   journal ", Some("My journal")),
            ("", None),
            ("School/ My journal", Some("School/My journal")),
            ("a//b", None),
            ("/a", None),
            ("a/../b", None),
            ("..", None),
            ("Pictures.assets", None),
            // A name Windows reserves for a device.
            ("con", None),
        ] {
            assert_eq!(clean_notebook_name(name).as_deref(), cleaned, "{name:?}");
        }
        assert!(clean_notebook_name(&"x".repeat(DAILY_NOTEBOOK_CHARS + 1)).is_none());
        // Focus sessions show on tasks only while the focus timer is on.
        let off = Settings { focus_timer: false, ..Settings::default() };
        assert!(!off.shown_task_details().focus && Settings::default().shown_task_details().focus);
    }

    fn tagged(tags: &[&[&str]]) -> TaskStore {
        let mut s = TaskStore::default();
        s.normalize();
        let inbox = s.inbox_id();
        for (i, tags) in tags.iter().enumerate() {
            let id = s.add_task(inbox, &format!("Task {i}"));
            s.task_mut(id).unwrap().tags = tags.iter().map(|t| (*t).to_owned()).collect();
        }
        s.dirty = false;
        s
    }

    fn tags_of(s: &TaskStore) -> Vec<Vec<&str>> {
        s.tasks.iter().map(|t| t.tags.iter().map(String::as_str).collect()).collect()
    }

    #[test]
    fn a_tag_has_an_automatic_colour_until_the_user_picks_one() {
        let mut s = tagged(&[&["Home"], &["Économie"]]);
        let auto = s.tag_color("home");
        assert_eq!(auto, s.tag_color("HOME"));
        assert_eq!(s.tag_color("économie"), s.tag_color("ÉCONOMIE"));
        assert!(LIST_COLORS.contains(&auto) && LIST_COLORS.contains(&s.tag_color("")));

        // Nothing is written until a colour is picked, so files stay as they were.
        let written = serde_json::to_string(&s).unwrap();
        assert!(!written.contains("tag_colors"));
        s.set_tag_color("home", None);
        assert!(!s.dirty);
        s.set_tag_color("Home", Some([1, 2, 3]));
        assert!(s.dirty);
        assert_eq!(s.tag_color("hOmE"), [1, 2, 3]);
        let back: TaskStore = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.tag_color("Home"), [1, 2, 3]);
        s.set_tag_color("home", None);
        assert_eq!(serde_json::to_string(&s).unwrap(), written);

        // A tag no task has any more is forgotten at the next change.
        s.set_tag_color("home", Some([1, 2, 3]));
        s.tasks[0].tags.clear();
        s.set_tag_color("économie", Some([4, 5, 6]));
        assert_eq!(auto_tag_color("ΟΣ"), auto_tag_color("ος"), "one tag, whatever its case");
        assert_eq!(s.tag_colors.keys().collect::<Vec<_>>(), ["économie"]);
    }

    #[test]
    fn renaming_a_tag_keeps_its_colour_and_place() {
        let mut s = tagged(&[&["a", "Work", "work"], &["b"], &["WORK"]]);
        assert!(s.place_tag("work", At::Start));
        let color = s.tag_color("work");
        assert_eq!(s.rename_tag("work", " #Day  job "), Some("Day job".into()));
        assert_eq!(tags_of(&s), [vec!["a", "Day job"], vec!["b"], vec!["Day job"]]);
        assert_eq!(s.tag_color("day job"), color);
        assert_eq!(s.tags_sorted(), ["Day job", "a", "b"]);

        // Only the capitals change.
        assert_eq!(s.rename_tag("day job", "DAY JOB"), Some("DAY JOB".into()));
        assert_eq!(s.tag_color("day job"), color);
        assert_eq!(s.tags_sorted()[0], "DAY JOB");

        s.dirty = false;
        for (from, to) in [("DAY JOB", "DAY JOB"), ("a", " # "), ("nothing", "x")] {
            assert_eq!(s.rename_tag(from, to), None);
        }
        assert!(!s.dirty);
    }

    #[test]
    fn renaming_onto_another_tag_joins_the_two() {
        let mut s = tagged(&[&["Exam", "test", "x"], &["TEST"], &["exam"]]);
        s.set_tag_color("exam", Some([1, 2, 3]));
        s.set_tag_color("test", Some([4, 5, 6]));
        assert!(s.place_tag("x", At::Start));
        assert_eq!(s.rename_tag("test", "exam"), Some("Exam".into()));
        assert_eq!(tags_of(&s), [vec!["Exam", "x"], vec!["Exam"], vec!["exam"]]);
        assert_eq!(s.tag_color("exam"), [1, 2, 3], "the tag that stays keeps its colour");
        assert_eq!(s.tag_colors.len(), 1);
        assert_eq!(s.tag_order, ["x", "exam"]);
    }

    #[test]
    fn deleting_a_tag_keeps_the_tasks() {
        let mut s = tagged(&[&["a", "Gone", "gone"], &["b"], &["GONE"]]);
        s.set_tag_color("gone", Some([1, 2, 3]));
        s.place_tag("gone", At::Start);
        assert_eq!((s.tag_count("gone"), s.delete_tag("gone")), (2, 2));
        assert_eq!(tags_of(&s), [vec!["a"], vec!["b"], vec![]]);
        assert!(s.tag_colors.is_empty() && !s.tag_order.contains(&"gone".to_owned()) && s.dirty);
    }

    #[test]
    fn tags_move_up_and_down() {
        let mut s = tagged(&[&["a", "b", "c"]]);
        assert!(!s.move_tag("a", -1) && !s.move_tag("C", 1));
        assert!(s.move_tag("C", -1));
        assert_eq!(s.tags_sorted(), ["a", "c", "b"]);
        assert!(s.move_tag("a", 1));
        assert_eq!(s.tags_sorted(), ["c", "a", "b"]);
    }

    #[test]
    fn typing_a_tag_as_shown_finds_its_tasks() {
        let s = tagged(&[&["Homework"], &[]]);
        assert!(s.tasks[0].matches("#home") && s.tasks[0].matches("home"));
        assert!(!s.tasks[1].matches("#home") && !s.tasks[1].matches("#"));
    }
}

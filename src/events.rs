//! Calendar events: classes, appointments and other blocks of time.
//!
//! Events live in their own file (`calendar.json`), apart from tasks, so an
//! older Magnetite that knows nothing about events never drops them when it
//! saves `tasks.json`. Like the task store, everything is a few flat `Vec`s.
//!
//! * A **calendar** groups events and gives them a colour. Local calendars are
//!   edited in Magnetite; a calendar with a [`Feed`] mirrors a calendar that
//!   lives elsewhere (Google, Outlook, iCloud, a school portal) and is
//!   read-only here.
//! * An **event** has a start and an exclusive end in local time. A repeating
//!   event stores its rule once (the same [`Recurrence`] tasks use) plus an
//!   optional last day and skipped dates; occurrences are projected only for
//!   the days on screen.

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};

use crate::model::{self, Id, RecurUnit, Recurrence};

/// Longest event title kept (imported feeds can carry anything).
pub const MAX_TITLE_CHARS: usize = 500;
/// Longest location or link kept.
pub const MAX_FIELD_CHARS: usize = 2000;
/// Longest notes kept.
pub const MAX_NOTES_CHARS: usize = 20_000;
/// Occurrences projected per event and visible range (a range is at most 42 days).
pub const MAX_OCCURRENCES: usize = 400;
/// Default calendar colours, offered when creating calendars.
pub const CALENDAR_COLORS: [[u8; 3]; 10] = model::LIST_COLORS;
/// Alert choices offered in the editor, in minutes before the start.
pub const ALERT_CHOICES: [u32; 8] = [0, 5, 10, 15, 30, 60, 120, 1440];

/// How often a subscribed calendar refreshes by default.
pub const DEFAULT_REFRESH_MIN: u32 = 60;

/// A calendar mirrored from a link (an `.ics` address).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feed {
    /// Normalised `https://` address. It often contains a secret token, so
    /// the UI shows only its host (see `feeds::display_url`).
    pub url: String,
    /// Minutes between automatic refreshes; 0 refreshes only on request.
    #[serde(default = "default_refresh")]
    pub refresh_min: u32,
    /// Last successful refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched: Option<NaiveDateTime>,
    /// Why the last refresh failed, cleared by the next success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn default_refresh() -> u32 {
    DEFAULT_REFRESH_MIN
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Calendar {
    /// Older files have no creation date. An event's start is not its creation day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<NaiveDateTime>,
    /// Older parents without a creation timestamp get an identity when
    /// archiving. Their creation day remains unknown for date filters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_identity: Option<i64>,
    pub id: Id,
    pub name: String,
    #[serde(default = "model::default_list_color")]
    pub color: [u8; 3],
    #[serde(default = "yes")]
    pub visible: bool,
    #[serde(default)]
    pub order: i64,
    /// `Some` for a subscribed (read-only) calendar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed: Option<Feed>,
}

impl Calendar {
    pub fn read_only(&self) -> bool {
        self.feed.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Older files have no creation date. An event's start is not its creation day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<NaiveDateTime>,
    pub id: Id,
    pub calendar: Id,
    pub title: String,
    /// All-day events start at midnight.
    pub start: NaiveDateTime,
    /// Exclusive. An all-day event ends at midnight after its last day.
    pub end: NaiveDateTime,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    /// A meeting or course link.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Recurrence>,
    /// Last day a repeating event can occur on (inclusive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_until: Option<NaiveDate>,
    /// Start dates of occurrences that were deleted or moved on their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip: Vec<NaiveDate>,
    /// Alert this many minutes before each occurrence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_min: Option<u32>,
    /// Start of the latest occurrence whose alert was shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alerted: Option<NaiveDateTime>,
    /// Stable iCalendar identity, kept across export and import.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uid: String,
}

impl Event {
    /// An event from `start` to `end`, ready for [`EventStore::insert`].
    pub fn new(calendar: Id, title: impl Into<String>, start: NaiveDateTime, end: NaiveDateTime) -> Self {
        Self {
            id: 0,
            created: None,
            calendar,
            title: title.into(),
            start,
            end,
            all_day: false,
            location: String::new(),
            url: String::new(),
            notes: String::new(),
            repeat: None,
            repeat_until: None,
            skip: Vec::new(),
            alert_min: None,
            alerted: None,
            uid: String::new(),
        }
    }

    pub fn duration(&self) -> Duration {
        (self.end - self.start).max(Duration::zero())
    }

    /// Case-insensitive match against title, location and notes.
    pub fn matches(&self, needle_lower: &str) -> bool {
        model::contains_ci(&self.title, needle_lower)
            || model::contains_ci(&self.location, needle_lower)
            || model::contains_ci(&self.notes, needle_lower)
    }

    /// The first occurrence that isn't over at `at`.
    pub fn next_from(&self, at: NaiveDateTime) -> Option<NaiveDateTime> {
        let mut starts = Vec::new();
        // Most repeats come round soon, and looking near finds few of them.
        [Some(7), Some(366), Some(3660), None].into_iter().find_map(|days| {
            let until = days.and_then(|d| at.checked_add_signed(Duration::days(d))).unwrap_or(NaiveDateTime::MAX);
            starts.clear();
            self.occurrences(at, until, &mut starts);
            starts.first().copied()
        })
    }

    /// The last occurrence that started before `at`.
    pub fn last_before(&self, at: NaiveDateTime) -> Option<NaiveDateTime> {
        let ended = self.repeat_until.filter(|_| self.repeat.is_some()).and_then(|d| d.succ_opt()).map(|d| d.and_time(NaiveTime::MIN));
        let until = ended.map_or(at, |e| e.min(at));
        let mut starts = Vec::new();
        [Some(7), Some(366), Some(3660), None].into_iter().find_map(|days| {
            let from = days.and_then(|d| until.checked_sub_signed(Duration::days(d))).map_or(self.start, |f| f.max(self.start));
            starts.clear();
            self.occurrences(from, until, &mut starts);
            starts.last().copied()
        })
    }

    /// Push the start of every occurrence that overlaps `[from, until)`.
    ///
    /// Repeating events jump straight to the first occurrence near `from`
    /// (with the same cadence and month-end clamping as repeating tasks), so
    /// the cost does not grow with how long ago the series began.
    pub fn occurrences(&self, from: NaiveDateTime, until: NaiveDateTime, out: &mut Vec<NaiveDateTime>) {
        if until <= from {
            return;
        }
        let len = self.duration();
        let overlaps = |s: NaiveDateTime| s < until && (s + len > from || (len.is_zero() && s >= from));
        let Some(rule) = self.repeat else {
            if overlaps(self.start) {
                out.push(self.start);
            }
            return;
        };
        let time = self.start.time();
        let first = self.start.date();
        // An occurrence that starts before `from` can still reach into it.
        let earliest = from.checked_sub_signed(len).unwrap_or(from).date();
        let mut day = if first >= earliest {
            Some(first)
        } else {
            rule.next_on_or_after(first, earliest)
        };
        let mut pushed = 0;
        while let Some(d) = day {
            if self.repeat_until.is_some_and(|u| d > u) {
                break;
            }
            let s = d.and_time(time);
            if s >= until || pushed >= MAX_OCCURRENCES {
                break;
            }
            if overlaps(s) && !self.skip.contains(&d) {
                out.push(s);
                pushed += 1;
            }
            let next = rule.next_after(d);
            if next <= d {
                break; // reached the end of the calendar
            }
            day = Some(next);
        }
    }

    /// Does an occurrence of this event start at `start`?
    pub fn occurs_at(&self, start: NaiveDateTime) -> bool {
        let Some(rule) = self.repeat else { return start == self.start };
        let (first, d) = (self.start.date(), start.date());
        // Checked on the rule itself, so long events that overlap many
        // occurrences can't hide the one asked about.
        start.time() == self.start.time()
            && d >= first
            && self.repeat_until.is_none_or(|u| d <= u)
            && !self.skip.contains(&d)
            && (d == first || rule.next_on_or_after(first, d) == Some(d))
    }

    /// Can the whole series move by `delta`? A rule every few weeks on
    /// several weekdays can't when a day would cross into another week: its
    /// weeks run Monday to Sunday, so that day would land in the wrong week.
    pub fn can_shift(&self, delta: Duration) -> bool {
        let Some(rule) = self.repeat.filter(|r| r.unit == RecurUnit::Week && r.every > 1 && r.weekdays & 0x7f != 0) else {
            return true;
        };
        let Some(start) = self.start.checked_add_signed(delta) else { return false };
        let days = (start.date() - self.start.date()).num_days();
        let r = days.rem_euclid(7);
        // Apart from whole weeks, every chosen weekday must stay inside its week.
        let fits = |off: i64| (0..7).filter(|d| rule.weekdays & (1 << d) != 0).all(|d| (0..7).contains(&(d + off)));
        r == 0 || fits(r) || fits(r - 7)
    }

    /// Shift the event (a whole series) by `delta`, moving its weekdays,
    /// last day and skipped dates along so every occurrence moves the same way.
    pub fn shift(&mut self, delta: Duration) {
        let (Some(start), Some(end)) = (self.start.checked_add_signed(delta), self.end.checked_add_signed(delta)) else {
            return;
        };
        let days = (start.date() - self.start.date()).num_days();
        self.start = start;
        self.end = end;
        if days != 0 {
            if let Some(rule) = self.repeat.as_mut() {
                if rule.unit == RecurUnit::Week && rule.weekdays != 0 {
                    rule.weekdays = rotate_weekdays(rule.weekdays, days);
                }
            }
            let by = Duration::days(days);
            self.repeat_until = self.repeat_until.map(|u| u.checked_add_signed(by).unwrap_or(u));
            for s in &mut self.skip {
                *s = s.checked_add_signed(by).unwrap_or(*s);
            }
        }
        self.alerted = None;
    }

    /// Bring hand-edited or imported values into range.
    pub fn normalize(&mut self) {
        self.title = clip(&model::clean_name(&self.title, "Untitled event"), MAX_TITLE_CHARS);
        self.location = clip(&single_line(&self.location), MAX_FIELD_CHARS);
        self.url = clip(self.url.trim(), MAX_FIELD_CHARS);
        self.notes = clip(&self.notes, MAX_NOTES_CHARS);
        // Checked arithmetic: a hand-edited file can hold the last
        // representable day, and loading must never panic.
        let later = |t: NaiveDateTime, by: Duration| t.checked_add_signed(by).unwrap_or(t);
        if self.all_day {
            self.start = self.start.date().and_time(NaiveTime::MIN);
            let end_day = if self.end.time() == NaiveTime::MIN { self.end.date() } else { self.end.date().succ_opt().unwrap_or(self.end.date()) };
            self.end = end_day.and_time(NaiveTime::MIN);
            if self.end <= self.start {
                self.end = later(self.start, Duration::days(1));
            }
        } else if self.end < self.start {
            self.end = later(self.start, Duration::hours(1));
        }
        if let Some(rule) = self.repeat.as_mut() {
            rule.every = rule.every.max(1);
            rule.weekdays &= 0x7f;
            rule.from_completion = false;
        }
        if self.repeat.is_none() {
            self.repeat_until = None;
            self.skip.clear();
        }
        self.skip.sort_unstable();
        self.skip.dedup();
        self.alert_min = self.alert_min.map(|m| m.min(4 * 7 * 24 * 60));
    }
}

/// Rotate a Monday-first weekday mask by `days` (a move to a later weekday
/// moves every selected day the same way).
pub fn rotate_weekdays(mask: u8, days: i64) -> u8 {
    let by = days.rem_euclid(7) as u32;
    let mask = u32::from(mask & 0x7f);
    (((mask << by) | (mask >> (7 - by))) & 0x7f) as u8
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max).collect() }
}

fn single_line(s: &str) -> String {
    s.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(", ")
}

/// Which occurrences of a repeating event an edit applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Only the occurrence starting at this moment.
    One(NaiveDateTime),
    /// The whole series.
    All,
}

/// All calendars and events. Serialised as one JSON document (`calendar.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventStore {
    #[serde(default = "one")]
    pub next_id: Id,
    #[serde(default)]
    pub calendars: Vec<Calendar>,
    /// Empty local calendar supplied while all local calendars are archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_placeholder: Option<Calendar>,
    /// Saved with a restore so a cleanup retry never overwrites later edits.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub pending_archive_cleanup: std::collections::BTreeSet<u64>,
    #[serde(default)]
    pub events: Vec<Event>,
    /// Show task due dates alongside events.
    #[serde(default = "yes")]
    pub show_tasks: bool,
    /// Calendar new events go to.
    #[serde(default)]
    pub default_calendar: Id,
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

impl Default for EventStore {
    fn default() -> Self {
        Self { next_id: 1, archive_placeholder: None, pending_archive_cleanup: Default::default(), calendars: Vec::new(), events: Vec::new(), show_tasks: true, default_calendar: 0, dirty: false, trash: Default::default() }
    }
}

impl EventStore {
    /// A fresh store with a "Classes" and a "Personal" calendar.
    pub fn with_defaults() -> Self {
        let mut s = Self::default();
        let classes = s.add_calendar("Classes", [94, 129, 244]);
        s.add_calendar("Personal", [52, 168, 83]);
        s.default_calendar = classes;
        s.dirty = true;
        s
    }

    pub fn alloc_id(&mut self) -> Id {
        let mut id = self.next_id.max(1);
        while self.event(id).is_some() || self.calendar(id).is_some() {
            id = id.wrapping_add(1).max(1);
        }
        self.next_id = id.wrapping_add(1).max(1);
        id
    }

    /// Repair invariants after loading: unique ids, events in existing
    /// calendars, at least one local calendar and values in range.
    pub fn normalize(&mut self) {
        let max_id = self.calendars.iter().map(|c| c.id).chain(self.events.iter().map(|e| e.id)).max().unwrap_or(0);
        if self.next_id <= max_id {
            self.next_id = max_id.wrapping_add(1).max(1);
        }
        let mut seen = std::collections::HashSet::new();
        let mut next = self.next_id;
        let taken: std::collections::HashSet<Id> =
            self.calendars.iter().map(|c| c.id).chain(self.events.iter().map(|e| e.id)).collect();
        let mut renumber = |id: &mut Id| {
            if *id == 0 || !seen.insert(*id) {
                while taken.contains(&next) || seen.contains(&next) {
                    next = next.wrapping_add(1).max(1);
                }
                *id = next;
                seen.insert(next);
            }
        };
        for c in &mut self.calendars {
            renumber(&mut c.id);
        }
        for e in &mut self.events {
            renumber(&mut e.id);
        }
        self.next_id = next.max(self.next_id);
        for c in &mut self.calendars {
            c.name = clip(&model::clean_name(&c.name, "Calendar"), 200);
            if let Some(f) = c.feed.as_mut() {
                f.refresh_min = f.refresh_min.min(7 * 24 * 60);
            }
        }
        if !self.calendars.iter().any(|c| !c.read_only()) {
            let id = self.add_calendar("Personal", [52, 168, 83]);
            self.default_calendar = id;
        }
        let fallback = self.writable_default();
        let ids: Vec<Id> = self.calendars.iter().map(|c| c.id).collect();
        for e in &mut self.events {
            if !ids.contains(&e.calendar) {
                e.calendar = fallback;
            }
            e.normalize();
        }
        self.default_calendar = fallback;
    }

    // ----- calendars ---------------------------------------------------

    pub fn add_calendar(&mut self, name: &str, color: [u8; 3]) -> Id {
        let id = self.alloc_id();
        let order = self.calendars.iter().map(|c| c.order).max().unwrap_or(0).saturating_add(1);
        self.calendars.push(Calendar { archive_identity: None, created: Some(chrono::Local::now().naive_local()), id, name: model::clean_name(name, "Calendar"), color, visible: true, order, feed: None });
        self.dirty = true;
        id
    }

    pub fn calendar(&self, id: Id) -> Option<&Calendar> {
        self.calendars.iter().find(|c| c.id == id)
    }

    /// Mutable access; marks the store dirty.
    pub fn calendar_mut(&mut self, id: Id) -> Option<&mut Calendar> {
        self.dirty = true;
        self.calendars.iter_mut().find(|c| c.id == id)
    }

    /// Calendars in display order: local ones first, then subscriptions.
    pub fn calendars_sorted(&self) -> Vec<&Calendar> {
        let mut v: Vec<&Calendar> = self.calendars.iter().collect();
        v.sort_by_key(|c| (c.read_only(), c.order, c.id));
        v
    }

    /// Put calendar `id` at `at` among the calendars of its kind (your own,
    /// or subscribed), numbering them in order. An anchor of the other kind
    /// counts as the end. Returns whether anything changed.
    pub fn place_calendar(&mut self, id: Id, at: model::At<Id>) -> bool {
        let Some(kind) = self.calendar(id).map(Calendar::read_only) else { return false };
        let now: Vec<Id> = self.calendars_sorted().iter().filter(|c| c.read_only() == kind).map(|c| c.id).collect();
        let mut seq = now.clone();
        at.insert(&mut seq, id);
        if seq == now {
            return false;
        }
        for (i, cid) in seq.iter().enumerate() {
            if let Some(c) = self.calendars.iter_mut().find(|c| c.id == *cid) {
                c.order = i as i64 + 1;
            }
        }
        self.dirty = true;
        true
    }

    /// Move a calendar one place up (`dir` < 0) or down among its kind.
    pub fn move_calendar(&mut self, id: Id, dir: i32) -> bool {
        let Some(kind) = self.calendar(id).map(Calendar::read_only) else { return false };
        let seq: Vec<Id> = self.calendars_sorted().iter().filter(|c| c.read_only() == kind).map(|c| c.id).collect();
        model::At::step(&seq, &id, dir).is_some_and(|at| self.place_calendar(id, at))
    }

    /// A local calendar for new events: the remembered one, else the first.
    pub fn writable_default(&self) -> Id {
        let ok = |id: Id| self.calendar(id).is_some_and(|c| !c.read_only());
        if ok(self.default_calendar) {
            return self.default_calendar;
        }
        self.calendars_sorted().into_iter().find(|c| !c.read_only()).map(|c| c.id).unwrap_or(0)
    }

    pub fn is_read_only(&self, calendar: Id) -> bool {
        self.calendar(calendar).is_some_and(Calendar::read_only)
    }

    pub fn is_visible(&self, calendar: Id) -> bool {
        self.calendar(calendar).is_some_and(|c| c.visible)
    }

    /// Move a calendar and its events to the trash, or unsubscribe from one
    /// (it is still where it came from). The last local calendar stays.
    /// Returns the number of events removed, or `None` if it was kept.
    pub fn delete_calendar(&mut self, id: Id) -> Option<usize> {
        let cal = self.calendar(id)?;
        let local = self.calendars.iter().filter(|c| !c.read_only()).count();
        if !cal.read_only() && local <= 1 {
            return None;
        }
        let calendar = cal.clone();
        let (gone, kept): (Vec<Event>, Vec<Event>) = std::mem::take(&mut self.events).into_iter().partition(|e| e.calendar == id);
        self.events = kept;
        self.calendars.retain(|c| c.id != id);
        self.default_calendar = self.writable_default();
        self.dirty = true;
        let n = gone.len();
        if !calendar.read_only() {
            self.trash.add(crate::trash::Item::Calendar { calendar, events: gone });
        }
        Some(n)
    }

    /// Once there is another calendar, take away the empty one that stood in
    /// while all of them were archived, unless it was used.
    pub fn drop_placeholder(&mut self) {
        if let Some(temp) = self.archive_placeholder.take() {
            if self.calendars.iter().any(|c| !c.read_only() && c.id != temp.id) && !self.events.iter().any(|e| e.calendar == temp.id) {
                self.calendars.retain(|c| *c != temp);
            } else {
                self.archive_placeholder = Some(temp);
            }
        }
    }

    /// Replace a subscribed calendar's events with a fresh copy.
    pub fn replace_feed_events(&mut self, calendar: Id, events: Vec<Event>) {
        // An event keeps its id across refreshes (matched by UID), so an open
        // editor or alert still points at it. Old ids are all below
        // `next_id`, so newly allocated ids never collide with them.
        let mut kept: std::collections::HashMap<String, Id> = self
            .events
            .iter()
            .filter(|e| e.calendar == calendar && !e.uid.is_empty())
            .map(|e| (e.uid.clone(), e.id))
            .collect();
        self.events.retain(|e| e.calendar != calendar);
        // Kept ids first, so a new id can never be one still to be kept.
        let mut fresh = Vec::new();
        for mut e in events {
            e.calendar = calendar;
            e.alert_min = None;
            e.normalize();
            match kept.remove(&e.uid).filter(|_| !e.uid.is_empty()) {
                Some(id) => {
                    e.id = id;
                    self.events.push(e);
                }
                None => fresh.push(e),
            }
        }
        for mut e in fresh {
            e.id = self.alloc_id();
            self.events.push(e);
        }
        self.dirty = true;
    }

    // ----- events ------------------------------------------------------

    pub fn event(&self, id: Id) -> Option<&Event> {
        self.events.iter().find(|e| e.id == id)
    }

    /// Mutable access; marks the store dirty.
    pub fn event_mut(&mut self, id: Id) -> Option<&mut Event> {
        self.dirty = true;
        self.events.iter_mut().find(|e| e.id == id)
    }

    /// Add an event (its id is assigned here); returns the new id.
    pub fn insert(&mut self, mut e: Event) -> Id {
        e.created = Some(model::now());
        self.reinsert(e)
    }

    /// Undo may need a fresh ID or a different writable calendar, but the
    /// original creation date (including unknown) still belongs to the event.
    pub fn reinsert(&mut self, mut e: Event) -> Id {
        e.id = self.alloc_id();
        if self.calendar(e.calendar).is_none_or(Calendar::read_only) {
            e.calendar = self.writable_default();
        }
        if e.uid.is_empty() {
            e.uid = new_uid(e.id);
        }
        e.normalize();
        let id = e.id;
        self.events.push(e);
        self.dirty = true;
        id
    }

    /// Import events into `calendar`. An event whose `uid` is already in that
    /// calendar replaces it instead of adding a duplicate. Returns
    /// `(added, updated)`.
    pub fn import(&mut self, calendar: Id, events: Vec<Event>) -> (usize, usize) {
        let (mut added, mut updated) = (0, 0);
        for mut e in events {
            e.calendar = calendar;
            let existing = (!e.uid.is_empty())
                .then(|| self.events.iter().position(|x| x.calendar == calendar && x.uid == e.uid))
                .flatten();
            match existing {
                Some(pos) => {
                    e.id = self.events[pos].id;
                    e.created = self.events[pos].created;
                    e.normalize();
                    self.events[pos] = e;
                    updated += 1;
                }
                None => {
                    self.insert(e);
                    added += 1;
                }
            }
        }
        self.dirty = true;
        (added, updated)
    }

    /// Delete an event entirely; returns it (for undo).
    pub fn delete(&mut self, id: Id) -> Option<Event> {
        let pos = self.events.iter().position(|e| e.id == id)?;
        self.dirty = true;
        let event = self.events.remove(pos);
        if let Some(calendar) = self.calendar(event.calendar).filter(|c| !c.read_only()).map(|c| (c.name.clone(), c.created)) {
            let (calendar, calendar_created) = calendar;
            self.trash.add(crate::trash::Item::Event { event: event.clone(), calendar, calendar_created });
        }
        Some(event)
    }

    /// Delete one occurrence of a repeating event (or the whole event when
    /// it doesn't repeat). Returns `true` when something was removed.
    pub fn delete_occurrence(&mut self, id: Id, start: NaiveDateTime) -> bool {
        let Some(e) = self.event(id) else { return false };
        if e.repeat.is_none() {
            return self.delete(id).is_some();
        }
        if !e.occurs_at(start) {
            return false;
        }
        if let Some(e) = self.event_mut(id) {
            e.skip.push(start.date());
            e.normalize();
        }
        true
    }

    /// Give one occurrence its own times: it is skipped in the series and
    /// becomes a separate event. Returns the new event's id.
    pub fn detach(&mut self, id: Id, start: NaiveDateTime) -> Option<Id> {
        let e = self.event(id)?;
        if e.repeat.is_none() || !e.occurs_at(start) {
            return None;
        }
        let mut copy = e.clone();
        copy.end = start + e.duration();
        copy.start = start;
        copy.repeat = None;
        copy.repeat_until = None;
        copy.skip.clear();
        copy.uid = String::new();
        copy.alerted = None;
        if let Some(series) = self.event_mut(id) {
            series.skip.push(start.date());
            series.normalize();
        }
        Some(self.insert(copy))
    }

    /// Move an occurrence so it starts at `new_start` (keeping its length).
    /// Returns the id of the event that now holds that occurrence.
    pub fn move_to(&mut self, id: Id, scope: Scope, new_start: NaiveDateTime) -> Option<Id> {
        let e = self.event(id)?;
        let from = match scope {
            Scope::One(s) => s,
            Scope::All => e.start,
        };
        let delta = new_start - from;
        if delta.is_zero() {
            return Some(id);
        }
        if scope == Scope::All && !e.can_shift(delta) {
            return None;
        }
        let target = match scope {
            Scope::One(s) if e.repeat.is_some() => self.detach(id, s)?,
            _ => id,
        };
        if let Some(e) = self.event_mut(target) {
            e.shift(delta);
        }
        Some(target)
    }

    /// Change the end of an occurrence (its start stays). Returns the id of
    /// the event that now holds that occurrence.
    pub fn resize(&mut self, id: Id, scope: Scope, new_end: NaiveDateTime) -> Option<Id> {
        let e = self.event(id)?;
        let occ = match scope {
            Scope::One(s) => s,
            Scope::All => e.start,
        };
        let len = (new_end - occ).max(Duration::minutes(15));
        if len == e.duration() {
            return Some(id);
        }
        let target = match scope {
            Scope::One(s) if e.repeat.is_some() => self.detach(id, s)?,
            _ => id,
        };
        if let Some(e) = self.event_mut(target) {
            e.end = e.start + len;
            e.alerted = None;
        }
        Some(target)
    }
}

/// A unique iCalendar UID for an event made here.
pub fn new_uid(id: Id) -> String {
    let now = chrono::Utc::now();
    format!("{}-{}-{id}@magnetite", now.format("%Y%m%dT%H%M%S"), now.timestamp_subsec_nanos())
}

/// Round `t` to the nearest multiple of `minutes` (within the same day when
/// possible).
pub fn snap(t: NaiveDateTime, minutes: u32) -> NaiveDateTime {
    let step = i64::from(minutes.max(1)) * 60;
    let secs = i64::from(t.time().num_seconds_from_midnight());
    let snapped = ((secs + step / 2) / step) * step;
    t.date().and_time(NaiveTime::MIN) + Duration::seconds(snapped)
}

/// The next whole hour after `now`, for a new event's default start.
pub fn next_hour(now: NaiveDateTime) -> NaiveDateTime {
    let base = now.date().and_hms_opt(now.hour(), 0, 0).unwrap_or(now);
    base + Duration::hours(1)
}

/// "9:00 – 10:15am", "11am – 1pm", "All day" or "Dec 1, 9am – Dec 2, 5pm".
pub fn time_range(start: NaiveDateTime, end: NaiveDateTime, all_day: bool) -> String {
    use crate::widgets::friendly_time;
    if all_day {
        let last = (end - Duration::days(1)).date();
        return if last <= start.date() {
            "All day".into()
        } else {
            format!("{} \u{2013} {}", start.format("%b %-d"), last.format("%b %-d"))
        };
    }
    if end.date() != start.date() && !(end.time() == NaiveTime::MIN && end.date() == start.date() + Duration::days(1)) {
        return format!(
            "{}, {} \u{2013} {}, {}",
            start.format("%b %-d"),
            friendly_time(start.time()),
            end.format("%b %-d"),
            friendly_time(end.time())
        );
    }
    if end == start {
        return friendly_time(start.time());
    }
    let (a, b) = (friendly_time(start.time()), friendly_time(end.time()));
    // "9 – 10:15am" when both are in the morning or both in the afternoon.
    let same_half = (start.hour() < 12) == (end.hour() < 12) && end.time() != NaiveTime::MIN;
    match a.strip_suffix("am").or_else(|| a.strip_suffix("pm")) {
        Some(bare) if same_half => format!("{bare} \u{2013} {b}"),
        _ => format!("{a} \u{2013} {b}"),
    }
}

/// "10 minutes before", "At start", "1 day before".
pub fn alert_label(min: Option<u32>) -> String {
    match min {
        None => "None".into(),
        Some(0) => "At start".into(),
        Some(m) if m % 1440 == 0 => {
            let d = m / 1440;
            if d == 1 { "1 day before".into() } else { format!("{d} days before") }
        }
        Some(m) if m % 60 == 0 => {
            let h = m / 60;
            if h == 1 { "1 hour before".into() } else { format!("{h} hours before") }
        }
        Some(m) => format!("{m} minutes before"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }
    fn dt(y: i32, m: u32, day: u32, h: u32, mi: u32) -> NaiveDateTime {
        d(y, m, day).and_hms_opt(h, mi, 0).unwrap()
    }
    fn occ(e: &Event, from: NaiveDateTime, until: NaiveDateTime) -> Vec<NaiveDateTime> {
        let mut v = Vec::new();
        e.occurrences(from, until, &mut v);
        v
    }

    /// Biology, Mon + Wed 9:00–10:15 until Dec 9. 2026-11-02 is a Monday.
    fn class() -> Event {
        let mut e = Event::new(1, "Biology 101", dt(2026, 11, 2, 9, 0), dt(2026, 11, 2, 10, 15));
        e.repeat = Some(Recurrence { weekdays: 0b101, ..Recurrence::simple(1, RecurUnit::Week) });
        e.repeat_until = Some(d(2026, 12, 9));
        e
    }

    #[test]
    fn a_weekly_class_occurs_on_its_days_until_the_end_of_term() {
        let e = class();
        let week = occ(&e, dt(2026, 11, 16, 0, 0), dt(2026, 11, 23, 0, 0));
        assert_eq!(week, [dt(2026, 11, 16, 9, 0), dt(2026, 11, 18, 9, 0)]);
        let last = occ(&e, dt(2026, 12, 7, 0, 0), dt(2026, 12, 14, 0, 0));
        assert_eq!(last, [dt(2026, 12, 7, 9, 0), dt(2026, 12, 9, 9, 0)]);
        assert!(occ(&e, dt(2026, 12, 14, 0, 0), dt(2026, 12, 21, 0, 0)).is_empty());
        // Nothing before the first class.
        assert!(occ(&e, dt(2026, 10, 26, 0, 0), dt(2026, 11, 2, 0, 0)).is_empty());
        assert!(e.occurs_at(dt(2026, 11, 4, 9, 0)));
        assert!(!e.occurs_at(dt(2026, 11, 5, 9, 0)));
    }

    #[test]
    fn long_running_series_and_overlapping_starts_are_found() {
        let mut daily = Event::new(1, "Night shift", dt(2020, 1, 1, 22, 0), dt(2020, 1, 2, 6, 0));
        daily.repeat = Some(Recurrence::simple(1, RecurUnit::Day));
        // The shift that began the evening before still overlaps the morning.
        let v = occ(&daily, dt(2026, 11, 20, 0, 0), dt(2026, 11, 20, 12, 0));
        assert_eq!(v, [dt(2026, 11, 19, 22, 0)]);
        // A one-off event that began earlier and is still running.
        let trip = Event::new(1, "Trip", dt(2026, 11, 18, 8, 0), dt(2026, 11, 22, 18, 0));
        assert_eq!(occ(&trip, dt(2026, 11, 20, 0, 0), dt(2026, 11, 21, 0, 0)), [dt(2026, 11, 18, 8, 0)]);
        // A point in time (no length) inside the range.
        let due = Event::new(1, "Bell", dt(2026, 11, 20, 8, 0), dt(2026, 11, 20, 8, 0));
        assert_eq!(occ(&due, dt(2026, 11, 20, 0, 0), dt(2026, 11, 21, 0, 0)).len(), 1);
    }

    #[test]
    fn skipped_dates_and_huge_ranges_are_bounded() {
        let mut e = class();
        e.skip.push(d(2026, 11, 18));
        let week = occ(&e, dt(2026, 11, 16, 0, 0), dt(2026, 11, 23, 0, 0));
        assert_eq!(week, [dt(2026, 11, 16, 9, 0)]);
        let mut every_day = Event::new(1, "x", NaiveDate::MIN.and_time(NaiveTime::MIN), NaiveDate::MIN.and_hms_opt(1, 0, 0).unwrap());
        every_day.repeat = Some(Recurrence::simple(1, RecurUnit::Day));
        assert_eq!(occ(&every_day, dt(2026, 1, 1, 0, 0), dt(2028, 1, 1, 0, 0)).len(), MAX_OCCURRENCES);
        let far = NaiveDate::MAX.and_time(NaiveTime::MIN);
        let mut last = Event::new(1, "end", far, far);
        last.repeat = Some(Recurrence::simple(u16::MAX, RecurUnit::Year));
        assert!(occ(&last, dt(2026, 1, 1, 0, 0), far).is_empty());
    }

    #[test]
    fn moving_one_class_detaches_it_and_moving_all_moves_the_weekdays() {
        let mut s = EventStore::with_defaults();
        let cal = s.writable_default();
        let id = s.insert(Event { calendar: cal, ..class() });
        // Move only Wednesday Nov 18 to Thursday 1pm.
        let moved = s.move_to(id, Scope::One(dt(2026, 11, 18, 9, 0)), dt(2026, 11, 19, 13, 0)).unwrap();
        assert_ne!(moved, id);
        let copy = s.event(moved).unwrap();
        assert_eq!((copy.start, copy.end), (dt(2026, 11, 19, 13, 0), dt(2026, 11, 19, 14, 15)));
        assert!(copy.repeat.is_none());
        let series = s.event(id).unwrap();
        assert_eq!(occ(series, dt(2026, 11, 16, 0, 0), dt(2026, 11, 23, 0, 0)), [dt(2026, 11, 16, 9, 0)]);

        // Move the whole series a day later and an hour earlier: Tue + Thu 8am.
        s.move_to(id, Scope::All, dt(2026, 11, 3, 8, 0)).unwrap();
        let series = s.event(id).unwrap();
        let week = occ(series, dt(2026, 11, 23, 0, 0), dt(2026, 11, 30, 0, 0));
        assert_eq!(week, [dt(2026, 11, 24, 8, 0), dt(2026, 11, 26, 8, 0)]);
        assert_eq!(series.repeat_until, Some(d(2026, 12, 10)));
        assert_eq!(series.skip, [d(2026, 11, 19)]);
    }

    #[test]
    fn resizing_keeps_a_minimum_length_and_detaches_one_occurrence() {
        let mut s = EventStore::with_defaults();
        let cal = s.writable_default();
        let id = s.insert(Event { calendar: cal, ..class() });
        s.resize(id, Scope::All, dt(2026, 11, 2, 11, 0)).unwrap();
        assert_eq!(s.event(id).unwrap().duration(), Duration::hours(2));
        s.resize(id, Scope::All, dt(2026, 11, 2, 9, 5)).unwrap();
        assert_eq!(s.event(id).unwrap().duration(), Duration::minutes(15));
        let one = s.resize(id, Scope::One(dt(2026, 11, 4, 9, 0)), dt(2026, 11, 4, 12, 0)).unwrap();
        assert_ne!(one, id);
        assert_eq!(s.event(one).unwrap().end, dt(2026, 11, 4, 12, 0));
        assert!(s.event(id).unwrap().skip.contains(&d(2026, 11, 4)));
    }

    #[test]
    fn deleting_an_occurrence_skips_it_and_a_single_event_disappears() {
        let mut s = EventStore::with_defaults();
        let cal = s.writable_default();
        let id = s.insert(Event { calendar: cal, ..class() });
        assert!(!s.delete_occurrence(id, dt(2026, 11, 3, 9, 0)), "not an occurrence");
        assert!(s.delete_occurrence(id, dt(2026, 11, 4, 9, 0)));
        assert_eq!(s.event(id).unwrap().skip, [d(2026, 11, 4)]);
        let one = s.insert(Event::new(cal, "Dentist", dt(2026, 11, 5, 15, 0), dt(2026, 11, 5, 16, 0)));
        assert!(s.delete_occurrence(one, dt(2026, 11, 5, 15, 0)));
        assert!(s.event(one).is_none());
    }

    #[test]
    fn a_series_every_two_weeks_moves_only_within_its_weeks() {
        let mut s = EventStore::with_defaults();
        let cal = s.writable_default();
        // Every other week on Friday and Sunday, from Friday Nov 6, 2026.
        let mut e = Event::new(cal, "Shift", dt(2026, 11, 6, 9, 0), dt(2026, 11, 6, 10, 0));
        e.repeat = Some(Recurrence { weekdays: 0b1010000, ..Recurrence::simple(2, RecurUnit::Week) });
        let id = s.insert(e);
        // A day later would put Sunday's occurrence on a Monday of the next week.
        assert_eq!(s.move_to(id, Scope::All, dt(2026, 11, 7, 9, 0)), None);
        assert_eq!(s.event(id).unwrap().start, dt(2026, 11, 6, 9, 0));
        // Earlier in the week is fine: Wednesday and Friday.
        assert_eq!(s.move_to(id, Scope::All, dt(2026, 11, 4, 9, 0)), Some(id));
        let rule = s.event(id).unwrap().repeat.unwrap();
        assert_eq!(rule.weekdays, 0b10100);
        // Any time of day, and a single occurrence, can always move.
        assert!(s.move_to(id, Scope::All, dt(2026, 11, 4, 13, 0)).is_some());
        assert!(s.move_to(id, Scope::One(dt(2026, 11, 6, 13, 0)), dt(2026, 11, 9, 13, 0)).is_some());
        // Weekly series rotate freely.
        let mut weekly = Event::new(cal, "Weekly", dt(2026, 11, 6, 9, 0), dt(2026, 11, 6, 10, 0));
        weekly.repeat = Some(Recurrence { weekdays: 0b1010000, ..Recurrence::simple(1, RecurUnit::Week) });
        let w = s.insert(weekly);
        assert!(s.move_to(w, Scope::All, dt(2026, 11, 7, 9, 0)).is_some());
    }

    #[test]
    fn long_events_and_the_last_day_never_break_lookups() {
        // Each occurrence lasts 402 days, so hundreds overlap any moment.
        let mut long = Event::new(1, "Long", dt(2026, 1, 1, 9, 0), dt(2027, 2, 7, 9, 0));
        long.repeat = Some(Recurrence::simple(1, RecurUnit::Day));
        assert!(long.occurs_at(dt(2027, 1, 20, 9, 0)));
        assert!(!long.occurs_at(dt(2027, 1, 20, 10, 0)));
        let last = NaiveDate::MAX.and_time(NaiveTime::MIN);
        let mut s = EventStore::default();
        s.calendars.push(Calendar { archive_identity: None, created: None, id: 1, name: "A".into(), color: [0; 3], visible: true, order: 0, feed: None });
        let mut edge = Event::new(1, "Edge", last, last);
        edge.all_day = true;
        edge.id = 2;
        s.events.push(edge);
        s.normalize();
        assert_eq!(s.events.len(), 1);
    }

    #[test]
    fn weekday_masks_rotate_both_ways() {
        assert_eq!(rotate_weekdays(0b101, 1), 0b1010);
        assert_eq!(rotate_weekdays(0b1000000, 1), 0b1);
        assert_eq!(rotate_weekdays(0b1, -1), 0b1000000);
        assert_eq!(rotate_weekdays(0b10101, 7), 0b10101);
    }

    #[test]
    fn calendars_reorder_among_their_own_kind() {
        let mut s = EventStore::default();
        let a = s.add_calendar("A", [0; 3]);
        let b = s.add_calendar("B", [0; 3]);
        let c = s.add_calendar("C", [0; 3]);
        let feed = |s: &mut EventStore, name: &str| {
            let id = s.add_calendar(name, [0; 3]);
            s.calendar_mut(id).unwrap().feed = Some(Feed { url: format!("https://example.com/{name}.ics"), refresh_min: 60, fetched: None, error: None });
            id
        };
        let x = feed(&mut s, "X");
        let y = feed(&mut s, "Y");
        let order = |s: &EventStore| s.calendars_sorted().iter().map(|c| c.id).collect::<Vec<_>>();
        s.dirty = false;
        assert!(s.place_calendar(c, model::At::Before(a)));
        assert_eq!(order(&s), vec![c, a, b, x, y]);
        assert!(s.dirty);
        assert!(s.place_calendar(y, model::At::Before(x)));
        assert_eq!(order(&s), vec![c, a, b, y, x]);
        // Subscriptions stay after your own calendars: an anchor of the other kind is the end.
        assert!(!s.place_calendar(x, model::At::Before(c)));
        assert_eq!(order(&s), vec![c, a, b, y, x]);
        assert!(s.move_calendar(a, -1));
        assert_eq!(order(&s), vec![a, c, b, y, x]);
        assert!(!s.move_calendar(a, -1));
        assert!(!s.move_calendar(x, 1));
        assert!(!s.place_calendar(9999, model::At::Start));
    }

    #[test]
    fn normalize_repairs_hand_edits_and_keeps_a_local_calendar() {
        let mut s = EventStore::default();
        let mut feed_only = Calendar { archive_identity: None, created: None, id: 3, name: "Feed".into(), color: [0; 3], visible: true, order: 0, feed: None };
        feed_only.feed = Some(Feed { url: "https://example.com/a.ics".into(), refresh_min: 60, fetched: None, error: None });
        s.calendars.push(feed_only);
        let mut bad = Event::new(99, "  ", dt(2026, 11, 2, 10, 0), dt(2026, 11, 2, 9, 0));
        bad.id = 3; // clashes with the calendar
        s.events.push(bad.clone());
        s.events.push(bad);
        s.normalize();
        assert!(s.calendars.iter().any(|c| !c.read_only()));
        let ids: std::collections::HashSet<_> = s.calendars.iter().map(|c| c.id).chain(s.events.iter().map(|e| e.id)).collect();
        assert_eq!(ids.len(), s.calendars.len() + s.events.len());
        for e in &s.events {
            assert_eq!(e.title, "Untitled event");
            assert!(e.end > e.start);
            assert_eq!(e.calendar, s.writable_default());
        }
        assert!(s.next_id > *ids.iter().max().unwrap());
    }

    #[test]
    fn importing_the_same_uid_updates_instead_of_duplicating() {
        let mut s = EventStore::with_defaults();
        let cal = s.writable_default();
        let mut e = Event::new(cal, "Exam", dt(2026, 12, 3, 9, 0), dt(2026, 12, 3, 11, 0));
        e.uid = "exam-1@school".into();
        assert_eq!(s.import(cal, vec![e.clone()]), (1, 0));
        e.title = "Final exam".into();
        assert_eq!(s.import(cal, vec![e]), (0, 1));
        assert_eq!(s.events.len(), 1);
        assert_eq!(s.events[0].title, "Final exam");
    }

    #[test]
    fn refreshing_a_subscription_keeps_event_ids() {
        let mut s = EventStore::with_defaults();
        let feed = s.add_calendar("Feed", [0, 0, 0]);
        let event = |uid: &str, title: &str| Event { uid: uid.into(), ..Event::new(feed, title, dt(2026, 12, 3, 9, 0), dt(2026, 12, 3, 10, 0)) };
        s.replace_feed_events(feed, vec![event("a@x", "Exam"), event("b@x", "Quiz")]);
        let id_a = s.events.iter().find(|e| e.uid == "a@x").unwrap().id;
        s.replace_feed_events(feed, vec![event("a@x", "Final exam"), event("c@x", "Lab"), event("", "No uid")]);
        let a = s.events.iter().find(|e| e.uid == "a@x").unwrap();
        assert_eq!((a.id, a.title.as_str()), (id_a, "Final exam"));
        assert!(!s.events.iter().any(|e| e.uid == "b@x"));
        let ids: std::collections::HashSet<_> = s.events.iter().map(|e| e.id).chain(s.calendars.iter().map(|c| c.id)).collect();
        assert_eq!(ids.len(), s.events.len() + s.calendars.len());
    }

    #[test]
    fn json_round_trip_keeps_series_details() {
        let mut s = EventStore::with_defaults();
        let cal = s.writable_default();
        let mut e = class();
        e.calendar = cal;
        e.location = "Room 204".into();
        e.url = "https://meet.example.com/bio".into();
        e.alert_min = Some(10);
        e.skip.push(d(2026, 11, 25));
        s.insert(e);
        let json = serde_json::to_string(&s).unwrap();
        let mut back: EventStore = serde_json::from_str(&json).unwrap();
        back.normalize();
        assert_eq!(back.events, s.events);
        assert_eq!(back.calendars, s.calendars);
        // An empty file still loads.
        let empty: EventStore = serde_json::from_str("{}").unwrap();
        assert!(empty.show_tasks);
    }

    #[test]
    fn labels_and_snapping() {
        assert_eq!(time_range(dt(2026, 11, 2, 9, 0), dt(2026, 11, 2, 10, 15), false), "9 \u{2013} 10:15am");
        assert_eq!(time_range(dt(2026, 11, 2, 11, 0), dt(2026, 11, 2, 13, 0), false), "11am \u{2013} 1pm");
        assert_eq!(time_range(dt(2026, 11, 2, 23, 0), dt(2026, 11, 3, 0, 0), false), "11pm \u{2013} 12am");
        assert_eq!(time_range(dt(2026, 11, 2, 0, 0), dt(2026, 11, 3, 0, 0), true), "All day");
        assert_eq!(time_range(dt(2026, 11, 2, 0, 0), dt(2026, 11, 5, 0, 0), true), "Nov 2 \u{2013} Nov 4");
        assert_eq!(alert_label(Some(10)), "10 minutes before");
        assert_eq!(alert_label(Some(60)), "1 hour before");
        assert_eq!(alert_label(Some(1440)), "1 day before");
        assert_eq!(snap(dt(2026, 11, 2, 9, 7), 15), dt(2026, 11, 2, 9, 0));
        assert_eq!(snap(dt(2026, 11, 2, 9, 8), 15), dt(2026, 11, 2, 9, 15));
        assert_eq!(snap(dt(2026, 11, 2, 23, 58), 15), dt(2026, 11, 3, 0, 0));
        assert_eq!(next_hour(dt(2026, 11, 2, 9, 7)), dt(2026, 11, 2, 10, 0));
    }
}

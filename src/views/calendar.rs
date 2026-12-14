//! Calendar views: the Tasks section's month grid and week board, and the
//! shared pieces of the Calendar section (`planner`), which adds events and
//! Day/Week time grids (`timegrid`) with an event editor (`editor`).
//!
//! * Only tasks inside the visible range (42 or 7 days) are gathered each
//!   frame, into one small sorted `Vec`, so the per-frame cost does not grow
//!   with how far the store reaches into the past or future.
//! * Recurring tasks also show their upcoming occurrences as faded "ghost"
//!   chips, projected with `Recurrence::next_after` exactly the way completing
//!   the task rolls it forward. Ghosts are not draggable; clicking one opens
//!   the real task.
//! * Chips and cards are drag sources carrying [`DragTask`]; every day is a
//!   drop target that reschedules the task (time of day kept, reminder and
//!   start date shifted by the same number of days). Because the payload is
//!   shared, tasks can also be dropped onto sidebar lists.
//! * View state (mode, period, selected day, quick-add popup) lives in egui's
//!   temporary memory: nothing is persisted and nothing is kept per task.
//!
//! Keyboard (when no text field has focus): arrows move the selected day,
//! PageUp/PageDown change the period, `T`/Home jumps to today, `M`/`W`
//! switch Month/Week and Enter adds a task on the selected day.

use std::sync::Arc;

use chrono::{Datelike, Duration, NaiveDate, NaiveTime, Weekday};
use eframe::egui::{
    self, text::LayoutJob, text::TextWrapping, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley,
    Id as EId, Key, LayerId, Layout, Modifiers, Order, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextFormat,
    UiBuilder,
};

use chrono::NaiveDateTime;

use crate::model::{self, Id, Recurrence, Task};
use crate::state::{priority_rank, AppState, Selection, Smart};
use crate::theme::{self, Palette};
use crate::views::{self, DragTask};
use crate::widgets;

pub mod editor;
pub mod planner;
mod timegrid;

/// Drag-and-drop payload for one occurrence of an event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragEvent {
    pub id: Id,
    /// Start of the occurrence being dragged.
    pub at: NaiveDateTime,
    /// Minutes between the event's start and where it was grabbed, so a
    /// block dropped in a time grid lands where it was let go.
    pub grab_min: i64,
}

// ---------------------------------------------------------------------------
// Pure date helpers (unit-tested)
// ---------------------------------------------------------------------------

/// Calendar layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CalMode {
    #[default]
    Month,
    Week,
    /// One day (Calendar section only).
    Day,
}

/// Days shown by the month grid (always 6 full weeks, so the grid never jumps).
pub const MONTH_DAYS: usize = 42;
/// Maximum projected entries per task (a displayed month spans 42 days).
pub const GHOST_ITER_CAP: usize = 60;

/// `d + n` days, saturating at chrono's range instead of panicking.
pub fn add_days(d: NaiveDate, n: i64) -> NaiveDate {
    Duration::try_days(n).and_then(|dd| d.checked_add_signed(dd)).unwrap_or(d)
}

/// First day of the week containing `d`.
pub fn week_start(d: NaiveDate, monday_first: bool) -> NaiveDate {
    let back = if monday_first { d.weekday().num_days_from_monday() } else { d.weekday().num_days_from_sunday() };
    add_days(d, -i64::from(back))
}

pub fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap_or(d)
}

/// First cell of the 6×7 month grid for the month containing `d`.
pub fn month_grid_start(d: NaiveDate, monday_first: bool) -> NaiveDate {
    week_start(first_of_month(d), monday_first)
}

/// First visible day and number of visible days.
pub fn visible_range(mode: CalMode, anchor: NaiveDate, monday_first: bool) -> (NaiveDate, usize) {
    match mode {
        CalMode::Month => (month_grid_start(anchor, monday_first), MONTH_DAYS),
        CalMode::Week => (week_start(anchor, monday_first), 7),
        CalMode::Day => (anchor, 1),
    }
}

/// Is `d` inside the range starting at `start` spanning `n` days?
pub fn in_range(d: NaiveDate, start: NaiveDate, n: usize) -> bool {
    d >= start && (d - start).num_days() < n as i64
}

/// Move a date by whole periods (months clamp to the month's last day).
pub fn shift_period(mode: CalMode, d: NaiveDate, dir: i32) -> NaiveDate {
    match mode {
        CalMode::Month => model::add_months(d, dir),
        CalMode::Week => add_days(d, 7 * i64::from(dir)),
        CalMode::Day => add_days(d, i64::from(dir)),
    }
}

/// "November 2026".
pub fn month_title(d: NaiveDate) -> String {
    d.format("%B %Y").to_string()
}

/// "Nov 16 – 22, 2026", "Nov 30 – Dec 6, 2026" or "Dec 28, 2026 – Jan 3, 2027".
pub fn week_title(start: NaiveDate) -> String {
    range_title(start, add_days(start, 6))
}

fn range_title(start: NaiveDate, end: NaiveDate) -> String {
    if start.year() != end.year() {
        format!("{} \u{2013} {}", start.format("%b %-d, %Y"), end.format("%b %-d, %Y"))
    } else if start.month() != end.month() {
        format!("{} \u{2013} {}", start.format("%b %-d"), end.format("%b %-d, %Y"))
    } else {
        format!("{} \u{2013} {}", start.format("%b %-d"), end.format("%-d, %Y"))
    }
}

/// Title for `n` days from `start` ("Nov 30 \u{2013} Dec 4, 2026" for a work week).
pub fn week_title_n(start: NaiveDate, n: usize) -> String {
    range_title(start, add_days(start, n.max(1) as i64 - 1))
}

/// ISO week number of the week starting at `start`.
pub fn iso_week(start: NaiveDate, monday_first: bool) -> u32 {
    let monday = if monday_first { start } else { add_days(start, 1) };
    monday.iso_week().week()
}

pub fn weekday_names(monday_first: bool) -> [&'static str; 7] {
    if monday_first {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
    } else {
        ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
    }
}

pub fn is_weekend(d: NaiveDate) -> bool {
    matches!(d.weekday(), Weekday::Sat | Weekday::Sun)
}

/// Push the occurrences of a recurring task (currently due on `due`) that
/// fall inside `[from, until)`, strictly after `due`.
///
/// Start at the first visible recurrence, preserving the same cadence and
/// month-end clamping as task completion. At most [`GHOST_ITER_CAP`] entries
/// are added.
pub fn occurrences_in_range(
    due: NaiveDate,
    rule: &Recurrence,
    from: NaiveDate,
    until: NaiveDate,
    out: &mut Vec<NaiveDate>,
) {
    if until <= from || due >= until {
        return;
    }
    let Some(mut occurrence) = rule.next_on_or_after(due, from) else { return };
    for _ in 0..GHOST_ITER_CAP {
        if occurrence >= until {
            break;
        }
        out.push(occurrence);
        occurrence = rule.next_after(occurrence);
    }
}

/// Move a task to `day`: keeps the time of day; shifts the reminder (and
/// re-arms it) and the start date by the same number of days. Returns
/// `false` when nothing changed.
pub fn reschedule(t: &mut Task, day: NaiveDate) -> bool {
    match t.due {
        Some(old) if old == day => false,
        Some(old) => {
            let delta = day - old;
            t.due = Some(day);
            if let Some(r) = t.reminder {
                t.reminder = Some(r.checked_add_signed(delta).unwrap_or(r));
                t.snoozed_until = None;
                t.reminder_fired = false;
            }
            if let Some(s) = t.start {
                t.start = Some(s.checked_add_signed(delta).unwrap_or(s));
            }
            true
        }
        None => {
            t.due = Some(day);
            true
        }
    }
}

/// Change only the deadline: a reminder keeps its offset from the due date,
/// and the start date is kept unless it would hide the task past its new due
/// date. Returns `false` if the task was already due that day.
pub fn change_due(t: &mut Task, day: NaiveDate) -> bool {
    let old = t.due;
    if old == Some(day) {
        return false;
    }
    t.due = Some(day);
    if let (Some(old), Some(rem)) = (old, t.reminder) {
        if let Some(shifted) = rem.checked_add_signed(day.signed_duration_since(old)) {
            t.reminder = Some(shifted);
            t.snoozed_until = None;
            t.reminder_fired = false;
        }
    }
    if t.start.is_some_and(|s| s > day) {
        t.start = None;
    }
    true
}

/// Remove a task's due date (and time). Returns `false` if it had none.
pub fn unschedule(t: &mut Task) -> bool {
    if t.due.is_none() {
        return false;
    }
    t.due = None;
    t.due_time = None;
    true
}

/// Parse a clock-time token: "9am", "9:30pm", "12pm", "9.30am", "14:05".
/// Bare numbers ("10") are ambiguous and rejected.
pub fn parse_time_token(tok: &str) -> Option<NaiveTime> {
    let s = tok.trim().to_ascii_lowercase();
    let (body, pm) = if let Some(b) = s.strip_suffix("am") {
        (b, Some(false))
    } else if let Some(b) = s.strip_suffix("pm") {
        (b, Some(true))
    } else {
        (s.as_str(), None)
    };
    let (h, m, sep) = match body.find([':', '.']) {
        Some(i) => (&body[..i], &body[i + 1..], body.as_bytes()[i]),
        None => (body, "", 0),
    };
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    if !digits(h) || h.len() > 2 || (!m.is_empty() && (m.len() != 2 || !digits(m))) {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let mi: u32 = if m.is_empty() { 0 } else { m.parse().ok()? };
    match pm {
        Some(pm) => {
            if !(1..=12).contains(&h) {
                return None;
            }
            NaiveTime::from_hms_opt(h % 12 + if pm { 12 } else { 0 }, mi, 0)
        }
        // 24-hour clock needs "HH:MM" (a '.' would catch "chapter 3.14").
        None if sep == b':' => NaiveTime::from_hms_opt(h, mi, 0),
        None => None,
    }
}

/// Split a leading or trailing time off a quick-add title:
/// "Dentist at 3pm" → ("Dentist", 15:00), "9:30am standup" → ("standup", 9:30).
pub fn split_time(title: &str) -> (String, Option<NaiveTime>) {
    let words: Vec<&str> = title.split_whitespace().collect();
    if words.len() >= 2 {
        let last = words.len() - 1;
        if let Some(t) = parse_time_token(words[last].strip_prefix('@').unwrap_or(words[last])) {
            let mut end = last;
            if end >= 2 && matches!(words[end - 1].to_ascii_lowercase().as_str(), "at" | "@") {
                end -= 1;
            }
            return (words[..end].join(" "), Some(t));
        }
        if let Some(t) = parse_time_token(words[0].strip_prefix('@').unwrap_or(words[0])) {
            return (words[1..].join(" "), Some(t));
        }
    }
    (title.trim().to_string(), None)
}

// ---------------------------------------------------------------------------
// View state (egui temp memory)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct QuickAdd {
    day: NaiveDate,
    text: String,
    pos: Pos2,
    /// First frame: request focus and ignore the click that opened it.
    fresh: bool,
}

#[derive(Clone, Debug)]
struct CalState {
    mode: CalMode,
    /// Week shows Monday to Friday only (Calendar section setting).
    work_week: bool,
    /// Month shown by the Calendar section's mini month, when browsed away
    /// from the current period.
    mini: Option<NaiveDate>,
    /// Defines the visible period (any day inside it).
    anchor: NaiveDate,
    /// Highlighted day; always inside the visible period.
    selected: NaiveDate,
    show_day_panel: bool,
    quick_add: Option<QuickAdd>,
    /// Text of the "add a task" field in the day panel.
    panel_text: String,
    /// Day a non-empty `panel_text` draft was started for. It stays attached
    /// to that day when another day is selected.
    panel_day: Option<NaiveDate>,
    /// `today` last frame (to follow the date when the app stays open overnight).
    seen_today: NaiveDate,
    /// The Calendar section's state (events, Day view, new-event popup).
    planner: bool,
}

impl CalState {
    fn new(today: NaiveDate) -> Self {
        Self {
            mode: CalMode::Month,
            work_week: false,
            mini: None,
            anchor: today,
            selected: today,
            show_day_panel: true,
            quick_add: None,
            panel_text: String::new(),
            panel_day: None,
            seen_today: today,
            planner: false,
        }
    }

    fn range(&self, monday: bool) -> (NaiveDate, usize) {
        if self.work_week && self.mode == CalMode::Week {
            return (week_start(self.anchor, true), 5);
        }
        visible_range(self.mode, self.anchor, monday)
    }

    fn visible(&self, d: NaiveDate, monday: bool) -> bool {
        let (s, n) = self.range(monday);
        in_range(d, s, n)
    }

    /// Previous / next period; the selected day moves along.
    fn go(&mut self, dir: i32, monday: bool) {
        self.anchor = shift_period(self.mode, self.anchor, dir);
        self.selected = shift_period(self.mode, self.selected, dir);
        if !self.visible(self.selected, monday) {
            let (start, _) = self.range(monday);
            self.selected = match self.mode {
                CalMode::Month => first_of_month(self.anchor),
                CalMode::Week | CalMode::Day => start,
            };
        }
    }

    fn go_today(&mut self, today: NaiveDate) {
        self.anchor = today;
        self.selected = today;
    }

    fn set_mode(&mut self, mode: CalMode) {
        if mode != self.mode {
            self.mode = mode;
            self.anchor = self.selected;
        }
    }

    /// Select a visible day (clicks). Keeps the period unless it is hidden.
    fn select(&mut self, d: NaiveDate, monday: bool) {
        self.selected = d;
        if !self.visible(d, monday) {
            self.anchor = d;
        }
    }

    /// Keyboard navigation: the month follows the selection.
    fn select_follow(&mut self, d: NaiveDate, monday: bool) {
        self.selected = d;
        let leave_month = self.mode == CalMode::Month && (d.month(), d.year()) != (self.anchor.month(), self.anchor.year());
        if leave_month || !self.visible(d, monday) {
            self.anchor = d;
        }
    }

    fn follow_today(&mut self, today: NaiveDate, monday: bool) {
        if self.seen_today == today {
            return;
        }
        if self.selected == self.seen_today {
            self.selected = today;
            if !self.visible(today, monday) {
                self.anchor = today;
            }
        }
        self.seen_today = today;
    }
}

// ---------------------------------------------------------------------------
// Per-frame data
// ---------------------------------------------------------------------------

/// One chip: a task (or a projected occurrence of one) on a visible day.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// Offset from the first visible day.
    day: u8,
    /// Index into `store.tasks` (verified against `id` before use).
    idx: usize,
    id: Id,
    ghost: bool,
    done: bool,
    time: Option<NaiveTime>,
    prio: u8,
    order: i64,
    /// Start of the occurrence for an event entry; `None` for a task.
    event: Option<NaiveDateTime>,
}

impl Entry {
    /// Open before done, all-day before timed (then by time), events before
    /// tasks at the same time, real before ghost, then priority and manual order.
    fn key(&self) -> (u8, bool, Option<NaiveTime>, bool, bool, u8, i64, Id) {
        (self.day, self.done, self.time, self.event.is_none(), self.ghost, self.prio, self.order, self.id)
    }
}

/// What a calendar gathers: one selection's tasks (Tasks section) or every
/// dated task plus events (Calendar section).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Tasks,
    Planner,
}

struct Gathered {
    entries: Vec<Entry>,
    /// `entries[offsets[d]..offsets[d + 1]]` are the entries of day `d`.
    offsets: [usize; MONTH_DAYS + 1],
    /// Tasks of the selection without a due date.
    unscheduled: usize,
}

impl Gathered {
    fn day(&self, d: usize) -> &[Entry] {
        if d >= MONTH_DAYS {
            return &[];
        }
        self.entries.get(self.offsets[d]..self.offsets[d + 1]).unwrap_or(&[])
    }
}

fn show_done(st: &AppState) -> bool {
    st.settings.show_completed || st.selection == Selection::Smart(Smart::Completed)
}

/// Does the Calendar section show this task? Every dated task when task due
/// dates are on (Tasks itself must be on too).
fn planner_shows_tasks(st: &AppState) -> bool {
    st.settings.tasks_section && st.events.show_tasks
}

fn gather(st: &AppState, start: NaiveDate, days: usize, scope: Scope) -> Gathered {
    let days = days.min(MONTH_DAYS);
    let planner = scope == Scope::Planner;
    let needle = if planner { String::new() } else { st.filter.trim().to_lowercase() };
    let show_done = if planner { true } else { show_done(st) };
    let tasks_on = !planner || planner_shows_tasks(st);
    let in_scope = |t: &Task| planner || st.in_selection(t);
    let end = add_days(start, days as i64);
    let ghost_from = start.max(st.today);
    let mut entries: Vec<Entry> = Vec::new();
    let mut occ: Vec<NaiveDate> = Vec::new();
    let mut unscheduled = 0;
    for (idx, t) in st.store.tasks.iter().enumerate().filter(|_| tasks_on) {
        let done = t.is_done();
        if done && !show_done {
            continue;
        }
        let Some(due) = t.due else {
            if in_scope(t) && t.matches(&needle) && (!planner || !done) {
                unscheduled += 1;
            }
            continue;
        };
        let in_view = due >= start && due < end;
        let rule = if done { None } else { t.recurrence.as_ref().filter(|_| due < end) };
        if !in_view && rule.is_none() {
            continue;
        }
        if !in_scope(t) || !t.matches(&needle) {
            continue;
        }
        let base = Entry {
            day: 0,
            idx,
            id: t.id,
            ghost: false,
            done,
            time: t.due_time,
            prio: priority_rank(t.priority),
            order: t.order,
            event: None,
        };
        if in_view {
            entries.push(Entry { day: (due - start).num_days() as u8, ..base });
        }
        if let Some(rule) = rule {
            occ.clear();
            // A task that repeats after completion starts its next interval
            // when it is completed: project from today, as completing it would.
            let first_due = if rule.from_completion { st.today } else { due };
            occurrences_in_range(first_due, rule, ghost_from, end, &mut occ);
            entries.extend(occ.iter().map(|&d| Entry { day: (d - start).num_days() as u8, ghost: true, ..base }));
        }
    }
    if planner {
        for o in visible_occurrences(st, start, days) {
            // An event appears on every day it touches.
            let last = o.last_day();
            let mut d = o.start.date().max(start);
            while d <= last && d < end {
                let time = (!o.all_day && d == o.start.date()).then(|| o.start.time());
                entries.push(Entry {
                    day: (d - start).num_days() as u8,
                    idx: o.idx,
                    id: o.id,
                    ghost: false,
                    done: false,
                    time,
                    prio: 0,
                    order: 0,
                    event: Some(o.start),
                });
                d = add_days(d, 1);
            }
        }
    }
    entries.sort_unstable_by_key(Entry::key);
    let mut offsets = [0usize; MONTH_DAYS + 1];
    for e in &entries {
        offsets[usize::from(e.day) + 1] += 1;
    }
    for d in 0..MONTH_DAYS {
        offsets[d + 1] += offsets[d];
    }
    Gathered { entries, offsets, unscheduled }
}

/// Look a task up by index, falling back to its id if the store changed
/// during this frame (e.g. a delete from a context menu).
fn task_at(st: &AppState, idx: usize, id: Id) -> Option<&Task> {
    st.store.tasks.get(idx).filter(|t| t.id == id).or_else(|| st.store.task(id))
}

/// The same for events.
fn event_at(st: &AppState, idx: usize, id: Id) -> Option<&crate::events::Event> {
    st.events.events.get(idx).filter(|e| e.id == id).or_else(|| st.events.event(id))
}

/// One occurrence of an event on screen.
#[derive(Clone, Copy, Debug)]
struct Occ {
    /// Index into `st.events.events` (verified against `id` before use).
    idx: usize,
    id: Id,
    calendar: Id,
    start: NaiveDateTime,
    end: NaiveDateTime,
    all_day: bool,
}

impl Occ {
    /// Last day the occurrence covers (an end at midnight belongs to the day before).
    fn last_day(&self) -> NaiveDate {
        if self.end > self.start && self.end.time() == NaiveTime::MIN {
            add_days(self.end.date(), -1)
        } else {
            self.end.date()
        }
    }
}

/// Occurrences of events in visible calendars that overlap `days` days from `start`.
fn visible_occurrences(st: &AppState, start: NaiveDate, days: usize) -> Vec<Occ> {
    let from = start.and_time(NaiveTime::MIN);
    let until = add_days(start, days as i64).and_time(NaiveTime::MIN);
    let visible: Vec<Id> = st.events.calendars.iter().filter(|c| c.visible).map(|c| c.id).collect();
    let mut out = Vec::new();
    let mut starts = Vec::new();
    for (idx, e) in st.events.events.iter().enumerate() {
        if !visible.contains(&e.calendar) {
            continue;
        }
        starts.clear();
        e.occurrences(from, until, &mut starts);
        let len = e.duration();
        out.extend(starts.iter().map(|&s| Occ { idx, id: e.id, calendar: e.calendar, start: s, end: s + len, all_day: e.all_day }));
    }
    out
}

/// Colour of a calendar (grey for a missing one).
fn calendar_color(st: &AppState, calendar: Id) -> Color32 {
    st.events.calendar(calendar).map(|c| theme::rgb(c.color)).unwrap_or(Color32::GRAY)
}

/// Text that stays readable on a solid `fill`.
fn text_on(fill: Color32) -> Color32 {
    let [r, g, b, _] = fill.to_array();
    let luma = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
    if luma > 160.0 { Color32::from_rgb(28, 30, 34) } else { Color32::WHITE }
}

/// Interactions collected while drawing and applied afterwards.
#[derive(Default)]
struct Acts {
    select_task: Option<Id>,
    select_day: Option<NaiveDate>,
    /// Reschedule (`Some(day)`) or unschedule (`None`).
    drop: Option<(Id, Option<NaiveDate>)>,
    toggle_done: Option<Id>,
    quick_add_at: Option<(NaiveDate, Pos2)>,
    show_panel: bool,
    /// An event occurrence was clicked.
    select_event: Option<(Id, NaiveDateTime)>,
    /// Move an occurrence (event, occurrence start, new start).
    move_event: Option<(Id, NaiveDateTime, NaiveDateTime)>,
    /// Change an occurrence's end (event, occurrence start, new end).
    resize_event: Option<(Id, NaiveDateTime, NaiveDateTime)>,
    /// Make an all-day event timed or the other way round (event, occurrence, new start, all day).
    retime_event: Option<(Id, NaiveDateTime, NaiveDateTime, bool)>,
    /// Give a task a due date and time (`None` = all day).
    set_due: Option<(Id, NaiveDate, Option<NaiveTime>)>,
    /// Start a new event (or task) here.
    new_event: Option<editor::NewAt>,
    /// Show this day in the Day view.
    open_day: Option<NaiveDate>,
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    let ctx = ui.ctx().clone();
    let monday = st.settings.week_starts_monday;
    let sid = EId::new("tempo_calendar_state");
    let mut cs = ctx.data(|d| d.get_temp::<CalState>(sid)).unwrap_or_else(|| CalState::new(st.today));
    cs.follow_today(st.today, monday);
    let pal = theme::palette(ui, &st.settings);
    let mut acts = Acts::default();

    let want_quick_add = keyboard(&ctx, st, &mut cs, monday);

    if cs.mode == CalMode::Day {
        cs.set_mode(CalMode::Week);
    }
    let before = cs.range(monday);
    let mut g = gather(st, before.0, before.1, Scope::Tasks);
    toolbar(ui, &mut cs, monday, st.today, &pal, &g);
    let (start, days) = cs.range(monday);
    if (start, days) != before {
        // Navigated this frame: draw the new period now; the toolbar's
        // summary catches up on the next (single) repaint.
        g = gather(st, start, days, Scope::Tasks);
        ctx.request_repaint();
    }

    unscheduled_tray(ui, st, g.unscheduled, Scope::Tasks, &pal, &mut acts);
    ui.add_space(4.0);

    let avail = ui.available_rect_before_wrap();
    let selected_rect = match cs.mode {
        CalMode::Month => {
            let (grid, panel) = split_month_area(avail, cs.show_day_panel);
            let r = month_grid(ui, st, &cs, grid, start, &g, &pal, &mut acts);
            if let Some(panel) = panel {
                let entries =
                    if in_range(cs.selected, start, days) { g.day((cs.selected - start).num_days() as usize) } else { &[] };
                day_panel(ui, st, &mut cs, panel, entries, &pal, &mut acts);
            }
            r
        }
        CalMode::Week | CalMode::Day => week_view(ui, st, &cs, avail, start, &g, &pal, &mut acts),
    };
    ui.advance_cursor_after_rect(avail);

    if want_quick_add {
        if let Some(r) = selected_rect {
            acts.quick_add_at = Some((cs.selected, r.left_top() + egui::vec2(4.0, 24.0)));
        }
    }
    apply(st, &mut cs, acts, monday);
    quick_add_popup(&ctx, st, &mut cs, &pal);
    ctx.data_mut(|d| d.insert_temp(sid, cs));
}

/// Calendar keyboard shortcuts; only while nothing else wants the keys.
/// Returns `true` when Enter asked for a quick-add on the selected day.
fn keyboard(ctx: &egui::Context, st: &AppState, cs: &mut CalState, monday: bool) -> bool {
    let busy = cs.quick_add.is_some()
        || st.cal.busy()
        || st.palette.open
        || st.show_settings
        || st.confirm.is_some()
        || st.name_dialog.is_some()
        || ctx.memory(|m| m.focused().is_some())
        || egui::Popup::is_any_open(ctx);
    if busy {
        return false;
    }
    let mut quick = false;
    ctx.input_mut(|i| {
        let mut key = |k: Key| i.consume_key(Modifiers::NONE, k);
        let step = |cs: &mut CalState, n: i64| {
            let mut d = add_days(cs.selected, n);
            // A Monday-to-Friday week skips the weekend.
            while cs.work_week && cs.mode == CalMode::Week && is_weekend(d) {
                d = add_days(d, n.signum());
            }
            cs.select_follow(d, monday)
        };
        if key(Key::ArrowLeft) {
            step(cs, -1);
        }
        if key(Key::ArrowRight) {
            step(cs, 1);
        }
        // In a Day view, up and down are free for scrolling the hours.
        if cs.mode != CalMode::Day && key(Key::ArrowUp) {
            step(cs, -7);
        }
        if cs.mode != CalMode::Day && key(Key::ArrowDown) {
            step(cs, 7);
        }
        if key(Key::PageUp) {
            cs.go(-1, monday);
        }
        if key(Key::PageDown) {
            cs.go(1, monday);
        }
        if key(Key::Home) || key(Key::T) {
            cs.go_today(st.today);
        }
        if key(Key::M) {
            cs.set_mode(CalMode::Month);
        }
        if key(Key::W) {
            cs.set_mode(CalMode::Week);
        }
        if cs.planner && key(Key::D) {
            cs.set_mode(CalMode::Day);
        }
        if key(Key::Enter) {
            quick = true;
        }
    });
    quick
}

fn toolbar(ui: &mut egui::Ui, cs: &mut CalState, monday: bool, today: NaiveDate, pal: &Palette, g: &Gathered) {
    let compact = ui.available_width() < 590.0;
    let navigation = |ui: &mut egui::Ui, cs: &mut CalState| {
        let (prev, next) = match cs.mode {
            CalMode::Month => ("Previous month (PgUp)", "Next month (PgDn)"),
            CalMode::Week | CalMode::Day => ("Previous week (PgUp)", "Next week (PgDn)"),
        };
        if crate::icons::button(ui, crate::icons::Icon::Back, false, prev).clicked() {
            cs.go(-1, monday);
        }
        let tip = format!("Jump to today, {} (T)", today.format("%A, %B %-d"));
        if crate::icons::text_button(ui, "Today", false, &tip).clicked() {
            cs.go_today(today);
        }
        if crate::icons::button(ui, crate::icons::Icon::Forward, false, next).clicked() {
            cs.go(1, monday);
        }
        ui.add_space(6.0);
        let (start, _) = cs.range(monday);
        let title = match cs.mode {
            CalMode::Month => month_title(cs.anchor),
            CalMode::Week | CalMode::Day => week_title(start),
        };
        ui.add(egui::Label::new(RichText::new(title).size(17.0)).truncate());
        if cs.mode == CalMode::Week && !compact {
            ui.label(RichText::new(format!("Week {}", iso_week(start, monday))).small().color(pal.muted));
        }
    };
    let modes = |ui: &mut egui::Ui, cs: &mut CalState| {
        let mut mode = cs.mode;
        let options = [(CalMode::Month, "Month", "Month view (M)".to_owned()), (CalMode::Week, "Week", "Week view (W)".to_owned())];
        if widgets::segmented(ui, &mut mode, &options, false) {
            cs.set_mode(mode);
        }
        if cs.mode == CalMode::Month {
            let r = crate::icons::text_button(ui, "Day", cs.show_day_panel, "Show or hide the selected day's agenda");
            if r.clicked() {
                cs.show_day_panel = !cs.show_day_panel;
            }
        }
        ui.separator();
        let real = g.entries.iter().filter(|e| !e.ghost);
        let (n, open) = real.fold((0usize, 0usize), |(n, o), e| (n + 1, o + usize::from(!e.done)));
        let period = if cs.mode == CalMode::Month { "on screen" } else { "this week" };
        let summary = match n {
            0 => format!("No tasks {period}"),
            _ if open == n => format!("{n} task{} {period}", if n == 1 { "" } else { "s" }),
            _ => format!("{open} open of {n} {period}"),
        };
        ui.label(RichText::new(summary).small().color(pal.muted));
    };
    if compact {
        ui.horizontal(|ui| navigation(ui, cs));
        ui.horizontal(|ui| ui.with_layout(Layout::right_to_left(Align::Center), |ui| modes(ui, cs)));
    } else {
        ui.horizontal(|ui| {
            navigation(ui, cs);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| modes(ui, cs));
        });
    }
    ui.add_space(2.0);
}

/// Split the month area into grid + optional day panel (side or below).
fn split_month_area(avail: Rect, want_panel: bool) -> (Rect, Option<Rect>) {
    const GAP: f32 = 10.0;
    if !want_panel {
        return (avail, None);
    }
    if avail.width() >= 860.0 {
        let w = (avail.width() * 0.26).clamp(240.0, 320.0);
        let grid = Rect::from_min_max(avail.min, egui::pos2(avail.right() - w - GAP, avail.bottom()));
        let panel = Rect::from_min_max(egui::pos2(avail.right() - w, avail.top()), avail.max);
        return (grid, Some(panel));
    }
    let min_grid = HEADER_H + 6.0 * 48.0;
    let h = (avail.height() * 0.32).clamp(140.0, 220.0);
    if avail.height() - h - GAP < min_grid {
        return (avail, None);
    }
    let grid = Rect::from_min_max(avail.min, egui::pos2(avail.right(), avail.bottom() - h - GAP));
    let panel = Rect::from_min_max(egui::pos2(avail.left(), avail.bottom() - h), avail.max);
    (grid, Some(panel))
}

fn apply(st: &mut AppState, cs: &mut CalState, acts: Acts, monday: bool) {
    if let Some(d) = acts.select_day {
        cs.select(d, monday);
    }
    if acts.show_panel {
        cs.show_day_panel = true;
    }
    if let Some(id) = acts.toggle_done {
        if st.store.toggle_done(id) {
            st.toast_ok("Recurring task: next occurrence scheduled");
        }
    }
    if let Some((id, day)) = acts.drop {
        move_task(st, id, day);
    }
    if let Some(id) = acts.select_task {
        if st.store.task(id).is_some() {
            st.select_task(id);
        }
    }
    if let Some((id, at)) = acts.select_event {
        st.select_event(id, Some(at));
    }
    if let Some((id, at, to)) = acts.move_event {
        planner::change_event(st, id, at, planner::Change::Move(to));
    }
    if let Some((id, at, end)) = acts.resize_event {
        planner::change_event(st, id, at, planner::Change::Resize(end));
    }
    if let Some((id, at, to, all_day)) = acts.retime_event {
        planner::change_event(st, id, at, planner::Change::Retime(to, all_day));
    }
    if let Some((id, day, time)) = acts.set_due {
        set_due(st, id, day, time);
    }
    if let Some(new) = acts.new_event {
        cs.select(new.start.date(), monday);
        st.cal.new_event = Some(new);
    }
    if let Some(day) = acts.open_day {
        cs.select(day, monday);
        cs.set_mode(CalMode::Day);
        cs.anchor = day;
    }
    if let Some((day, pos)) = acts.quick_add_at {
        cs.select(day, monday);
        cs.quick_add = Some(QuickAdd { day, text: String::new(), pos, fresh: true });
    }
}

/// Apply a drop: reschedule to `day`, or remove the due date for `None`.
fn move_task(st: &mut AppState, id: Id, day: Option<NaiveDate>) {
    let Some(orig) = st.store.task(id) else { return };
    let mut t = orig.clone();
    let changed = match day {
        Some(d) => reschedule(&mut t, d),
        None => unschedule(&mut t),
    };
    if !changed {
        return;
    }
    let visible = st.in_selection(&t);
    if let Some(dst) = st.store.task_mut(id) {
        *dst = t;
    }
    if !visible {
        // The task left the current selection; say where it went.
        let msg = match day {
            Some(d) => format!("Moved to {} (not shown in this view)", widgets::friendly_date(d, st.today)),
            None => "Due date removed (not shown in this view)".to_string(),
        };
        st.toast(msg);
    }
}

/// Give a task a due date and a time of day (`None` keeps it all day). The
/// reminder moves by the same amount, like a drag between days.
fn set_due(st: &mut AppState, id: Id, day: NaiveDate, time: Option<NaiveTime>) {
    let Some(orig) = st.store.task(id) else { return };
    let mut t = orig.clone();
    let before = t.due_datetime();
    reschedule(&mut t, day);
    t.due_time = time;
    if t.due_datetime() != before {
        // A snooze belonged to the old deadline's reminder.
        t.snoozed_until = None;
    }
    if let (Some(before), Some(after), Some(rem)) = (before, t.due_datetime(), orig.reminder) {
        if orig.due_time.is_some() && time.is_some() {
            // Keep the reminder's offset from a timed deadline.
            t.reminder = rem.checked_add_signed(after - before).or(Some(rem));
            t.reminder_fired = t.reminder.is_some_and(|r| r <= st.now) && orig.reminder_fired;
        }
    }
    if t != *orig {
        if let Some(dst) = st.store.task_mut(id) {
            *dst = t;
        }
    }
}

/// Create a task due on `day` in the current context. A leading/trailing
/// time ("Lab 2pm") becomes the due time. Returns the new id.
fn add_task_on(st: &mut AppState, day: NaiveDate, text: &str) -> Option<Id> {
    let (title, time) = split_time(text);
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let list = st.default_list_for_selection();
    let id = st.store.add_task(list, title);
    let tag = match &st.selection {
        Selection::Tag(tag) => Some(tag.clone()),
        _ => None,
    };
    let important = st.selection == Selection::Smart(Smart::Important);
    let remind = st.settings.default_reminder_min;
    if let Some(t) = st.store.task_mut(id) {
        t.due = Some(day);
        t.due_time = time;
        // Keep the new task visible in tag / important views.
        if let Some(tag) = tag {
            t.tags.push(tag);
        }
        t.important |= important;
        if let (Some(time), Some(min)) = (time, remind) {
            let due = day.and_time(time);
            t.reminder = due.checked_sub_signed(Duration::minutes(i64::from(min)))
                .filter(|at| *at > st.now);
        }
    }
    let when = match time {
        Some(tm) => format!("{} {}", widgets::friendly_date(day, st.today), widgets::friendly_time(tm)),
        None => widgets::friendly_date(day, st.today),
    };
    st.toast_ok(format!("Added \u{201c}{}\u{201d} ({when})", widgets::ellipsize(title, 40)));
    Some(id)
}

// ---------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------

const HEADER_H: f32 = 22.0;
const CHIP_H: f32 = 18.0;
const CHIP_GAP: f32 = 2.0;
const CARD_H: f32 = 40.0;
const CARD_GAP: f32 = 4.0;

fn fmt(font: FontId, color: Color32, strike: bool, italics: bool) -> TextFormat {
    TextFormat {
        font_id: font,
        color,
        italics,
        strikethrough: if strike { Stroke::new(1.0, color) } else { Stroke::NONE },
        ..Default::default()
    }
}

/// Single-line galley from styled parts, elided with "…" at `width`.
fn line(ui: &egui::Ui, parts: &[(&str, TextFormat)], width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    for (s, f) in parts {
        if !s.is_empty() {
            job.append(s, 0.0, f.clone());
        }
    }
    job.wrap = TextWrapping::truncate_at_width(width.max(1.0));
    ui.painter().layout_job(job)
}

/// Visual attributes of a task chip / card.
struct Look {
    bar: Color32,
    text: Color32,
    time: Color32,
    outline: Stroke,
    strike: bool,
}

fn look(ui: &egui::Ui, st: &AppState, t: &Task, ghost: bool, pal: &Palette) -> Look {
    let list = widgets::list_color(&st.store, t.list);
    let done = t.is_done();
    let overdue = !ghost && t.is_overdue(st.now);
    let text_color = ui.visuals().text_color();
    Look {
        bar: if ghost || done { list.gamma_multiply(0.5) } else { list },
        text: if overdue {
            pal.danger
        } else if done || ghost {
            pal.muted
        } else {
            text_color
        },
        time: if overdue { pal.danger } else { pal.muted },
        outline: if overdue {
            Stroke::new(1.0, pal.danger)
        } else if ghost {
            Stroke::new(1.0, list.gamma_multiply(0.45))
        } else {
            Stroke::NONE
        },
        strike: done,
    }
}

fn fade(c: Color32, a: f32) -> Color32 {
    if a >= 1.0 { c } else { c.gamma_multiply(a) }
}

/// Floating copy of a dragged chip that follows the pointer.
pub(crate) fn drag_preview(ctx: &egui::Context, galley: Arc<Galley>, bar: Color32, pal: &Palette) {
    let Some(p) = ctx.pointer_interact_pos() else { return };
    let size = egui::vec2(galley.size().x + 18.0, CHIP_H + 4.0);
    let r = Rect::from_min_size(p + egui::vec2(-size.x * 0.5, -size.y * 0.5), size);
    let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, EId::new("cal_drag_preview")));
    painter.rect(r.translate(egui::vec2(0.0, 2.0)), 5, Color32::from_black_alpha(40), Stroke::NONE, StrokeKind::Inside);
    painter.rect(r, 5, pal.card, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    painter.rect_filled(
        Rect::from_min_size(r.min, egui::vec2(3.0, r.height())),
        CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 },
        bar,
    );
    let pos = egui::pos2(r.left() + 10.0, r.center().y - galley.size().y * 0.5);
    painter.galley(pos, galley, pal.muted);
}

fn task_tooltip(ui: &mut egui::Ui, st: &AppState, id: Id, ghost: Option<NaiveDate>) {
    let Some(t) = st.store.task(id) else { return };
    let pal = theme::palette(ui, &st.settings);
    ui.set_max_width(300.0);
    ui.label(RichText::new(&t.title).strong());
    if let Some(l) = st.store.list(t.list) {
        widgets::pill(ui, &l.name, theme::rgb(l.color));
    }
    if let Some(day) = ghost {
        let rule = t.recurrence.map(|r| r.describe()).unwrap_or_default();
        ui.label(RichText::new(format!("↻ Upcoming: {}", day.format("%a, %b %-d"))).color(pal.muted));
        ui.label(RichText::new(rule).small().color(pal.muted));
        ui.label(RichText::new("Click to open the task").small().color(pal.muted));
        return;
    }
    if let Some((s, c)) = widgets::due_label(t, st.now, &pal) {
        let s = if t.is_overdue(st.now) { format!("Overdue ({s})") } else { s };
        ui.label(RichText::new(s).color(c));
    }
    if let Some(r) = t.recurrence {
        ui.label(RichText::new(format!("↻ {}", r.describe())).small().color(pal.muted));
    }
    if let Some(rem) = t.reminder {
        let s = format!("⏰ {} {}", widgets::friendly_date(rem.date(), st.today), widgets::friendly_time(rem.time()));
        ui.label(RichText::new(s).small().color(pal.muted));
    }
    let (done, total) = t.subtask_progress();
    if total > 0 {
        ui.label(RichText::new(format!("☑ {done}/{total} subtasks")).small().color(pal.muted));
    }
    if !t.is_done() {
        ui.label(RichText::new("Drag to another day to reschedule").small().color(pal.muted));
    }
}

/// Draw one task chip (month cell / tray) and handle its interactions.
///
/// A task shows a completion ring in its list's colour and no fill, so it
/// reads differently from an event, which is a filled block.
#[allow(clippy::too_many_arguments)]
fn chip(
    ui: &mut egui::Ui,
    st: &mut AppState,
    (idx, id, ghost): (usize, Id, bool),
    r: Rect,
    day: Option<NaiveDate>,
    faded: bool,
    pal: &Palette,
    acts: &mut Acts,
) {
    let eid = EId::new(("cal_chip", id, ghost, day));
    let sense = if ghost { Sense::click() } else { Sense::click_and_drag() };
    let resp = ui.interact(r, eid, sense);
    let ring_c = egui::pos2(r.left() + 8.0, r.center().y);
    // A ghost (an upcoming repeat) can't be completed, so it has no ring.
    let ring = (!ghost).then(|| ui.interact(Rect::from_center_size(ring_c, egui::vec2(16.0, 16.0)), eid.with("ring"), Sense::click()));
    let dragging = !ghost && resp.dragged();
    {
        let Some(t) = task_at(st, idx, id) else { return };
        let lk = look(ui, st, t, ghost, pal);
        let alpha = if dragging { 0.35 } else if faded { 0.6 } else { 1.0 };
        let time = t.due_time.filter(|_| day.is_some()).map(|tm| format!("{} ", widgets::friendly_time(tm)));
        let small = FontId::proportional(11.0);
        let galley = line(
            ui,
            &[
                (if ghost { "↻ " } else { "" }, fmt(small.clone(), fade(lk.time, alpha), false, false)),
                (time.as_deref().unwrap_or(""), fmt(small, fade(lk.time, alpha), false, false)),
                (&t.title, fmt(FontId::proportional(12.0), fade(lk.text, alpha), lk.strike, ghost)),
            ],
            r.width() - 20.0,
        );
        if ui.is_rect_visible(r) {
            let p = ui.painter();
            if resp.hovered() && !dragging {
                p.rect_filled(r, 4, ui.visuals().widgets.hovered.weak_bg_fill);
            }
            if lk.outline != Stroke::NONE && !ghost {
                p.rect_stroke(r, 4, Stroke::new(1.0, fade(lk.outline.color, alpha * 0.8)), StrokeKind::Inside);
            }
            if let Some(ring) = ring.as_ref() {
                paint_ring(p, ring_c, 4.5, fade(lk.bar, alpha), t.is_done(), ring.hovered(), pal);
            }
            let pos = egui::pos2(r.left() + 16.0, r.center().y - galley.size().y * 0.5);
            p.galley(pos, galley, lk.text);
        }
        if dragging {
            let g = line(ui, &[(&t.title, fmt(FontId::proportional(12.0), ui.visuals().text_color(), false, false))], 220.0);
            drag_preview(ui.ctx(), g, lk.bar, pal);
        }
    }
    if let Some(ring) = ring {
        let tip = if task_at(st, idx, id).is_some_and(Task::is_done) { "Mark not done" } else { "Complete" };
        if ring.on_hover_text(tip).clicked() {
            acts.toggle_done = Some(id);
        }
    }
    if !ghost {
        resp.dnd_set_drag_payload(DragTask(id));
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_ui(|ui| task_tooltip(ui, st, id, if ghost { day } else { None }));
    if resp.clicked() {
        acts.select_task = Some(id);
        acts.select_day = day.or(acts.select_day);
    }
    resp.context_menu(|ui| views::task_context_menu(ui, st, id));
}

/// A task's completion ring: hollow in its list colour, filled with a tick when done.
fn paint_ring(p: &egui::Painter, c: Pos2, radius: f32, color: Color32, done: bool, hovered: bool, pal: &Palette) {
    if done {
        p.circle_filled(c, radius + 0.5, color);
        tick(p, c, radius, Color32::WHITE);
    } else {
        p.circle_stroke(c, radius, Stroke::new(1.4, if hovered { pal.ok } else { color }));
        if hovered {
            tick(p, c, radius, pal.ok);
        }
    }
}

/// A painted check mark inside a ring of `radius`.
fn tick(p: &egui::Painter, c: Pos2, radius: f32, color: Color32) {
    let s = radius * 0.5;
    let pts = vec![c + egui::vec2(-s, 0.0), c + egui::vec2(-s * 0.25, s * 0.75), c + egui::vec2(s, -s * 0.7)];
    p.add(egui::Shape::line(pts, Stroke::new(1.4, color)));
}

/// Fill, text and edge colours of an event block. A timed event is a tinted
/// block with a solid edge; an all-day event is solid.
struct EventLook {
    fill: Color32,
    text: Color32,
    muted: Color32,
    edge: Color32,
}

fn event_look(ui: &egui::Ui, color: Color32, solid: bool, alpha: f32) -> EventLook {
    let dark = ui.visuals().dark_mode;
    if solid {
        let text = text_on(color);
        return EventLook { fill: fade(color, alpha), text: fade(text, alpha), muted: fade(text.gamma_multiply(0.8), alpha), edge: fade(color, alpha) };
    }
    let tint = color.gamma_multiply(if dark { 0.34 } else { 0.22 });
    let text = ui.visuals().strong_text_color();
    EventLook { fill: fade(tint, alpha), text: fade(text, alpha), muted: fade(ui.visuals().text_color().gamma_multiply(0.8), alpha), edge: fade(color, alpha) }
}

/// Draw one event chip in a month cell and handle its interactions.
#[allow(clippy::too_many_arguments)]
fn event_chip(ui: &mut egui::Ui, st: &mut AppState, e: &Entry, r: Rect, day: NaiveDate, faded: bool, pal: &Palette, acts: &mut Acts) {
    let Some(at) = e.event else { return };
    let eid = EId::new(("cal_event", e.id, at, day));
    let read_only = event_at(st, e.idx, e.id).is_none_or(|ev| st.events.is_read_only(ev.calendar));
    let resp = ui.interact(r, eid, if read_only { Sense::click() } else { Sense::click_and_drag() });
    let dragging = resp.dragged();
    {
        let Some(ev) = event_at(st, e.idx, e.id) else { return };
        let color = calendar_color(st, ev.calendar);
        let solid = ev.all_day || e.time.is_none();
        let alpha = if dragging { 0.35 } else if faded { 0.6 } else { 1.0 };
        let lk = event_look(ui, color, solid, alpha);
        let time = e.time.map(|t| format!("{} ", widgets::friendly_time(t)));
        let small = FontId::proportional(11.0);
        let galley = line(
            ui,
            &[(time.as_deref().unwrap_or(""), fmt(small, lk.muted, false, false)), (&ev.title, fmt(FontId::proportional(12.0), lk.text, false, false))],
            r.width() - 10.0,
        );
        if ui.is_rect_visible(r) {
            let p = ui.painter();
            let fill = if resp.hovered() && !dragging { lk.fill.gamma_multiply(1.25) } else { lk.fill };
            p.rect_filled(r, 4, fill);
            if !solid {
                p.rect_filled(Rect::from_min_size(r.min, egui::vec2(3.0, r.height())), CornerRadius { nw: 4, sw: 4, ne: 0, se: 0 }, lk.edge);
            }
            p.galley(egui::pos2(r.left() + 6.0, r.center().y - galley.size().y * 0.5), galley, lk.text);
        }
        if dragging {
            let g = line(ui, &[(&ev.title, fmt(FontId::proportional(12.0), ui.visuals().text_color(), false, false))], 220.0);
            drag_preview(ui.ctx(), g, color, pal);
        }
    }
    if !read_only {
        // Dragged from a later day of a multi-day event: keep that offset.
        let grab_min = (day - at.date()).num_days() * 24 * 60;
        resp.dnd_set_drag_payload(DragEvent { id: e.id, at, grab_min });
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_ui(|ui| planner::event_tooltip(ui, st, e.id, at));
    if resp.clicked() {
        acts.select_event = Some((e.id, at));
        acts.select_day = Some(day);
    }
    resp.context_menu(|ui| planner::event_menu(ui, st, e.id, at));
}

/// The payload released over `resp`, if it is a `T`. (egui's own take
/// would also throw away a payload of another type, so a target that accepts
/// both tasks and events must look before it takes.)
fn released<T: std::any::Any + Send + Sync>(resp: &egui::Response) -> Option<Arc<T>> {
    if egui::DragAndDrop::has_payload_of_type::<T>(&resp.ctx) { resp.dnd_release_payload::<T>() } else { None }
}

/// Shared drop-target behaviour of a day cell / column: tasks move to the
/// day; events move to it at the same time of day.
fn day_target(resp: &egui::Response, day: NaiveDate, acts: &mut Acts) -> bool {
    if let Some(p) = released::<DragTask>(resp) {
        acts.drop = Some((p.0, Some(day)));
    }
    if let Some(p) = released::<DragEvent>(resp) {
        let to = day.and_time(p.at.time()) - Duration::days(p.grab_min.div_euclid(24 * 60));
        acts.move_event = Some((p.id, p.at, to));
    }
    resp.dnd_hover_payload::<DragTask>().is_some() || resp.dnd_hover_payload::<DragEvent>().is_some()
}

// ---------------------------------------------------------------------------
// Month grid
// ---------------------------------------------------------------------------

/// Draw the 6×7 month grid. Returns the selected cell's rect.
#[allow(clippy::too_many_arguments)]
fn month_grid(
    ui: &mut egui::Ui,
    st: &mut AppState,
    cs: &CalState,
    rect: Rect,
    start: NaiveDate,
    g: &Gathered,
    pal: &Palette,
    acts: &mut Acts,
) -> Option<Rect> {
    let monday = st.settings.week_starts_monday;
    let cell_w = rect.width() / 7.0;
    let cell_h = ((rect.height() - HEADER_H) / 6.0).max(28.0);
    let text_color = ui.visuals().text_color();
    let other_month_fill = ui.visuals().extreme_bg_color.gamma_multiply(0.55);
    let weekend_fill = text_color.gamma_multiply(0.025);
    let hover_fill = ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(0.35);
    let base = EId::new("cal_month");

    let painter = ui.painter().clone();
    for (i, name) in weekday_names(monday).iter().enumerate() {
        let r = Rect::from_min_size(egui::pos2(rect.left() + i as f32 * cell_w, rect.top()), egui::vec2(cell_w, HEADER_H));
        painter.text(r.center(), Align2::CENTER_CENTER, *name, FontId::proportional(11.5), pal.muted);
    }

    let mut sel_rect = None;
    let mut drop_rect = None;
    for i in 0..MONTH_DAYS {
        let date = add_days(start, i as i64);
        let (row, col) = (i / 7, i % 7);
        let r = Rect::from_min_size(
            egui::pos2(rect.left() + col as f32 * cell_w, rect.top() + HEADER_H + row as f32 * cell_h),
            egui::vec2(cell_w, cell_h),
        );
        let in_month = (date.month(), date.year()) == (cs.anchor.month(), cs.anchor.year());
        let cell = ui.interact(r, base.with(i), Sense::click());
        if day_target(&cell, date, acts) {
            drop_rect = Some(r);
        }
        if date == cs.selected {
            sel_rect = Some(r);
        }

        // Background.
        if !in_month {
            painter.rect_filled(r, 0, other_month_fill);
        } else if is_weekend(date) {
            painter.rect_filled(r, 0, weekend_fill);
        }
        if date == cs.selected {
            painter.rect_filled(r, 0, pal.accent.gamma_multiply(0.10));
        } else if cell.hovered() {
            painter.rect_filled(r, 0, hover_fill);
        }

        // Day number ("Dec 1" on the first of a month, accent pill for today).
        let label = if date.day() == 1 { date.format("%b %-d").to_string() } else { date.day().to_string() };
        let is_today = date == st.today;
        let num_color = if is_today {
            widgets::contrast_text(pal.accent)
        } else if in_month {
            text_color
        } else {
            pal.muted.gamma_multiply(0.7)
        };
        let font = if is_today || date.day() == 1 { theme::bold(12.5) } else { FontId::proportional(12.5) };
        let num = painter.layout_no_wrap(label, font, num_color);
        let num_pos = egui::pos2(r.left() + 7.0, r.top() + 4.0);
        if is_today {
            let pill = Rect::from_min_size(num_pos, num.size()).expand2(egui::vec2(5.0, 1.5));
            painter.rect_filled(pill, 9, pal.accent);
        }
        let num_w = num.size().x;
        painter.galley(num_pos, num, num_color);

        // Chips.
        let day_entries = g.day(i);
        let n = day_entries.len();
        let chips_top = r.top() + 24.0;
        let avail = r.bottom() - 3.0 - chips_top;
        let slots = ((avail + CHIP_GAP) / (CHIP_H + CHIP_GAP)).floor().max(0.0) as usize;
        let shown = if n <= slots { n } else { slots.saturating_sub(1) };
        for (k, e) in day_entries.iter().take(shown).enumerate() {
            let y = chips_top + k as f32 * (CHIP_H + CHIP_GAP);
            let cr = Rect::from_min_size(egui::pos2(r.left() + 3.0, y), egui::vec2(r.width() - 6.0, CHIP_H));
            if e.event.is_some() {
                event_chip(ui, st, e, cr, date, !in_month, pal, acts);
            } else {
                chip(ui, st, (e.idx, e.id, e.ghost), cr, Some(date), !in_month, pal, acts);
            }
        }
        if n > shown {
            let more = n - shown;
            if slots > 0 {
                let y = chips_top + shown as f32 * (CHIP_H + CHIP_GAP);
                let mr = Rect::from_min_size(egui::pos2(r.left() + 3.0, y), egui::vec2(r.width() - 6.0, CHIP_H));
                let resp = ui.interact(mr, base.with(("more", i)), Sense::click());
                if resp.hovered() {
                    painter.rect_filled(mr, theme::radius(), hover_fill);
                }
                let c = if resp.hovered() { text_color } else { pal.muted };
                painter.text(
                    egui::pos2(mr.left() + 6.0, mr.center().y),
                    Align2::LEFT_CENTER,
                    format!("+{more} more"),
                    FontId::proportional(11.5),
                    c,
                );
                let tip = if cs.planner { "Show everything on this day" } else { "Show all tasks of this day" };
                if resp.on_hover_text(tip).clicked() {
                    acts.select_day = Some(date);
                    acts.show_panel = true;
                }
            } else {
                // No room for chips: a count badge next to the day number.
                let pos = egui::pos2(num_pos.x + num_w + 8.0, num_pos.y + 1.0);
                painter.text(pos, Align2::LEFT_TOP, format!("+{more}"), FontId::proportional(11.0), pal.muted);
            }
        }

        if cell.double_clicked() {
            if cs.planner {
                acts.new_event = Some(editor::NewAt::all_day(date, r.left_top() + egui::vec2(4.0, 24.0)));
            } else {
                acts.quick_add_at = Some((date, r.left_top() + egui::vec2(4.0, 24.0)));
            }
        } else if cell.clicked() {
            acts.select_day = Some(date);
        }
    }

    // Grid lines, then highlights on top.
    let grid = Rect::from_min_size(egui::pos2(rect.left(), rect.top() + HEADER_H), egui::vec2(rect.width(), cell_h * 6.0));
    let line_stroke = Stroke::new(1.0, pal.border);
    for c in 1..7 {
        let x = grid.left() + c as f32 * cell_w;
        painter.vline(x, grid.y_range(), line_stroke);
    }
    for r in 1..6 {
        let y = grid.top() + r as f32 * cell_h;
        painter.hline(grid.x_range(), y, line_stroke);
    }
    painter.rect_stroke(grid, 6, line_stroke, StrokeKind::Inside);
    if let Some(r) = sel_rect {
        painter.rect_stroke(r.shrink(0.5), 2, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
    }
    if let Some(r) = drop_rect {
        painter.rect_filled(r, 2, pal.accent.gamma_multiply(0.18));
        painter.rect_stroke(r.shrink(0.5), 2, Stroke::new(2.0, pal.accent), StrokeKind::Inside);
    }
    sel_rect
}

// ---------------------------------------------------------------------------
// Day panel (agenda of the selected day)
// ---------------------------------------------------------------------------

fn day_panel(
    ui: &mut egui::Ui,
    st: &mut AppState,
    cs: &mut CalState,
    rect: Rect,
    entries: &[Entry],
    pal: &Palette,
    acts: &mut Acts,
) {
    let day = cs.selected;
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("cal_day_panel").layout(Layout::top_down(Align::Min)));
    let frame = egui::Frame::new()
        .fill(pal.card)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(theme::card_radius())
        .inner_margin(egui::Margin::same(10));
    frame.show(&mut child, |ui| {
        // Inner margin (2×10) plus the 1px stroke on each side.
        ui.set_min_size(rect.size() - egui::vec2(22.0, 22.0));
        ui.set_max_width(rect.width() - 22.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(day.format("%A").to_string()).font(theme::bold(16.0)));
            let rel = (day - st.today).num_days();
            let tag = match rel {
                0 => Some(("Today", pal.accent)),
                1 => Some(("Tomorrow", pal.ok)),
                -1 => Some(("Yesterday", pal.muted)),
                _ => None,
            };
            if let Some((s, c)) = tag {
                widgets::pill(ui, s, c);
            }
        });
        let open = entries.iter().filter(|e| e.event.is_none() && !e.ghost && !e.done).count();
        let sub = match open {
            0 => day.format("%B %-d, %Y").to_string(),
            n => format!("{} ({n} open)", day.format("%B %-d, %Y")),
        };
        ui.label(RichText::new(sub).small().color(pal.muted));
        ui.separator();

        let list_h = (ui.available_height() - 34.0).max(40.0);
        egui::ScrollArea::vertical().id_salt("cal_day_rows").max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
            if entries.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new("Nothing scheduled").color(pal.muted));
                let help = if cs.planner {
                    "Double-click a day or type below to add an event. Drag events and tasks between days to move them."
                } else {
                    "Double-click a day or type below to add a task. Drag tasks between days to reschedule."
                };
                ui.label(RichText::new(help).small().color(pal.muted));
            }
            for e in entries {
                if e.event.is_some() {
                    event_row(ui, st, e, day, pal, acts);
                } else {
                    day_row(ui, st, e, day, pal, acts);
                }
            }
        });

        let target = match cs.panel_day {
            Some(draft_day) if !cs.panel_text.is_empty() => draft_day,
            _ => day,
        };
        let noun = if cs.planner { "an event" } else { "a task" };
        let hint = format!("Add {noun} on {}\u{2026}", day.format("%a, %b %-d"));
        if target != day {
            ui.label(RichText::new(format!("Draft for {}", target.format("%a, %b %-d"))).small().color(pal.muted));
        }
        let te = ui.add(egui::TextEdit::singleline(&mut cs.panel_text).hint_text(hint).desired_width(f32::INFINITY));
        let tip = if cs.planner {
            "Press Enter to add. A time like \u{201c}2pm\u{201d} or \u{201c}9\u{2013}10:15am\u{201d} sets when it happens; without one it lasts all day."
        } else {
            "Press Enter to add. A time like \u{201c}2pm\u{201d} or \u{201c}14:30\u{201d} sets the due time."
        };
        let te = te.on_hover_text(tip);
        cs.panel_day = (!cs.panel_text.is_empty()).then_some(target);
        if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let text = std::mem::take(&mut cs.panel_text);
            cs.panel_day = None;
            let added = if cs.planner {
                editor::add_from_text(st, editor::NewAt::all_day(target, Pos2::ZERO), &text, None).is_some()
            } else {
                add_task_on(st, target, &text).is_some()
            };
            if added {
                te.request_focus(); // keep typing the next one
            }
        }
    });
}

fn day_row(ui: &mut egui::Ui, st: &mut AppState, e: &Entry, day: NaiveDate, pal: &Palette, acts: &mut Acts) {
    let (rich, time_text, time_color, list_color) = {
        let Some(t) = task_at(st, e.idx, e.id) else { return };
        let overdue = !e.ghost && t.is_overdue(st.now);
        let mut rich = RichText::new(&t.title);
        if e.done {
            rich = rich.strikethrough().color(pal.muted);
        } else if e.ghost {
            rich = rich.italics().color(pal.muted);
        } else if overdue {
            rich = rich.color(pal.danger);
        }
        let time_text = t.due_time.map(widgets::friendly_time).unwrap_or_else(|| "All day".into());
        let time_color = if overdue { pal.danger } else { pal.muted };
        (rich, time_text, time_color, widgets::list_color(&st.store, t.list))
    };
    ui.horizontal(|ui| {
        if e.ghost {
            ui.add_sized([18.0, 18.0], egui::Label::new(RichText::new("↻").color(pal.muted)))
                .on_hover_text("Upcoming occurrence of a repeating task");
        } else {
            let mut done = e.done;
            let tip = if done { "Mark not done" } else { "Complete" };
            if ui.checkbox(&mut done, "").on_hover_text(tip).changed() {
                acts.toggle_done = Some(e.id);
            }
        }
        ui.add_sized([50.0, 18.0], egui::Label::new(RichText::new(time_text).small().color(time_color)));
        let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 18.0), Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.5, if e.ghost { list_color.gamma_multiply(0.5) } else { list_color });
        let sense = if e.ghost { Sense::click() } else { Sense::click_and_drag() };
        let r = ui.add(egui::Label::new(rich).truncate().sense(sense));
        if !e.ghost {
            r.dnd_set_drag_payload(DragTask(e.id));
            if r.dragged() {
                if let Some(t) = task_at(st, e.idx, e.id) {
                    let g = line(ui, &[(&t.title, fmt(FontId::proportional(12.0), ui.visuals().text_color(), false, false))], 220.0);
                    drag_preview(ui.ctx(), g, list_color, pal);
                }
            }
        }
        let ghost_day = if e.ghost { Some(day) } else { None };
        let r = r.on_hover_cursor(CursorIcon::PointingHand).on_hover_ui(|ui| task_tooltip(ui, st, e.id, ghost_day));
        if r.clicked() {
            acts.select_task = Some(e.id);
        }
        r.context_menu(|ui| views::task_context_menu(ui, st, e.id));
    });
}

/// An event in the day agenda: colour edge, time range, title and place.
fn event_row(ui: &mut egui::Ui, st: &mut AppState, e: &Entry, day: NaiveDate, pal: &Palette, acts: &mut Acts) {
    let Some(at) = e.event else { return };
    let (title, when, place, color, read_only) = {
        let Some(ev) = event_at(st, e.idx, e.id) else { return };
        let when = crate::events::time_range(at, at + ev.duration(), ev.all_day);
        (ev.title.clone(), when, ev.location.clone(), calendar_color(st, ev.calendar), st.events.is_read_only(ev.calendar))
    };
    ui.horizontal(|ui| {
        let (edge, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), Sense::hover());
        ui.painter().rect_filled(Rect::from_center_size(edge.center(), egui::vec2(4.0, 16.0)), 2, color);
        ui.add_sized([92.0, 18.0], egui::Label::new(RichText::new(when).small().color(pal.muted)).truncate());
        let r = ui.add(egui::Label::new(RichText::new(&title).strong()).truncate().sense(if read_only { Sense::click() } else { Sense::click_and_drag() }));
        if !read_only {
            r.dnd_set_drag_payload(DragEvent { id: e.id, at, grab_min: (day - at.date()).num_days() * 24 * 60 });
            if r.dragged() {
                let g = line(ui, &[(&title, fmt(FontId::proportional(12.0), ui.visuals().text_color(), false, false))], 220.0);
                drag_preview(ui.ctx(), g, color, pal);
            }
        }
        let r = r.on_hover_cursor(CursorIcon::PointingHand).on_hover_ui(|ui| planner::event_tooltip(ui, st, e.id, at));
        if r.clicked() {
            acts.select_event = Some((e.id, at));
        }
        r.context_menu(|ui| planner::event_menu(ui, st, e.id, at));
        // The place only when there is room for more than a sliver of it.
        if !place.is_empty() && ui.available_width() > 70.0 {
            ui.add(egui::Label::new(RichText::new(place).small().color(pal.muted)).truncate());
        }
    });
}

// ---------------------------------------------------------------------------
// Week board
// ---------------------------------------------------------------------------

/// Draw seven day columns. Returns the selected column's rect.
#[allow(clippy::too_many_arguments)]
fn week_view(
    ui: &mut egui::Ui,
    st: &mut AppState,
    cs: &CalState,
    rect: Rect,
    start: NaiveDate,
    g: &Gathered,
    pal: &Palette,
    acts: &mut Acts,
) -> Option<Rect> {
    const HDR: f32 = 48.0;
    const ADD_H: f32 = 22.0;
    let monday = st.settings.week_starts_monday;
    let names = weekday_names(monday);
    let col_w = rect.width() / 7.0;
    let text_color = ui.visuals().text_color();
    let hover_fill = ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(0.35);
    let weekend_fill = text_color.gamma_multiply(0.025);
    let base = EId::new("cal_week");
    let painter = ui.painter().clone();
    let mut sel_rect = None;
    let mut drop_col: Option<usize> = None;

    // Header row.
    for (i, name) in names.iter().enumerate() {
        let date = add_days(start, i as i64);
        let hr = Rect::from_min_size(egui::pos2(rect.left() + i as f32 * col_w, rect.top()), egui::vec2(col_w, HDR));
        let resp = ui.interact(hr, base.with(("hdr", i)), Sense::click());
        if day_target(&resp, date, acts) {
            drop_col = Some(i);
        }
        if date == cs.selected {
            sel_rect = Some(hr);
            painter.rect_filled(hr, 0, pal.accent.gamma_multiply(0.10));
        } else if resp.hovered() {
            painter.rect_filled(hr, 0, hover_fill);
        }
        let is_today = date == st.today;
        let name_color = if is_today { pal.accent } else { pal.muted };
        painter.text(egui::pos2(hr.center().x, hr.top() + 10.0), Align2::CENTER_CENTER, name.to_uppercase(), FontId::proportional(10.5), name_color);
        let num_color = if is_today { widgets::contrast_text(pal.accent) } else { text_color };
        let num = painter.layout_no_wrap(date.day().to_string(), theme::bold(17.0), num_color);
        let c = egui::pos2(hr.center().x, hr.top() + 31.0);
        if is_today {
            painter.circle_filled(c, 13.0, pal.accent);
        }
        painter.galley(c - num.size() * 0.5, num, num_color);
        let resp = resp.on_hover_text(date.format("%A, %B %-d, %Y").to_string());
        if resp.double_clicked() {
            acts.quick_add_at = Some((date, egui::pos2(hr.left() + 4.0, hr.bottom())));
        } else if resp.clicked() {
            acts.select_day = Some(date);
        }
    }

    // Body (scrolls when a day has many tasks).
    let body = Rect::from_min_max(egui::pos2(rect.left(), rect.top() + HDR), rect.max);
    let tallest = (0..7).map(|i| g.day(i).len()).max().unwrap_or(0) as f32;
    let content_h = (6.0 + tallest * (CARD_H + CARD_GAP) + ADD_H + 12.0).max(body.height());
    let mut child = ui.new_child(UiBuilder::new().max_rect(body).id_salt("cal_week_body").layout(Layout::top_down(Align::Min)));
    egui::ScrollArea::vertical().id_salt("cal_week_scroll").auto_shrink([false, false]).show(&mut child, |ui| {
        let (crect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), content_h), Sense::hover());
        let painter = ui.painter().clone();
        for i in 0..7 {
            let date = add_days(start, i as i64);
            let col = Rect::from_min_size(egui::pos2(crect.left() + i as f32 * col_w, crect.top()), egui::vec2(col_w, content_h));
            let resp = ui.interact(col, base.with(("col", i)), Sense::click());
            if day_target(&resp, date, acts) {
                drop_col = Some(i);
            }
            if date == cs.selected {
                painter.rect_filled(col, 0, pal.accent.gamma_multiply(0.06));
            } else if is_weekend(date) {
                painter.rect_filled(col, 0, weekend_fill);
            }
            if drop_col == Some(i) {
                painter.rect_filled(col, 0, pal.accent.gamma_multiply(0.16));
            }
            let mut y = col.top() + 6.0;
            for e in g.day(i) {
                let cr = Rect::from_min_size(egui::pos2(col.left() + 4.0, y), egui::vec2(col_w - 8.0, CARD_H));
                card(ui, st, e, cr, date, pal, acts);
                y += CARD_H + CARD_GAP;
            }
            // "+ Add" button.
            let ar = Rect::from_min_size(egui::pos2(col.left() + 4.0, y), egui::vec2(col_w - 8.0, ADD_H));
            let add = ui.interact(ar, base.with(("add", i)), Sense::click());
            if add.hovered() {
                painter.rect_filled(ar, theme::radius(), hover_fill);
            }
            let c = if add.hovered() { text_color } else { pal.muted };
            painter.text(egui::pos2(ar.left() + 8.0, ar.center().y), Align2::LEFT_CENTER, "+ Add", FontId::proportional(12.0), c);
            if add.on_hover_text(format!("Add a task on {}", date.format("%a, %b %-d"))).clicked() {
                acts.quick_add_at = Some((date, ar.left_bottom()));
            }
            if resp.double_clicked() {
                acts.quick_add_at = Some((date, egui::pos2(col.left() + 4.0, y)));
            } else if resp.clicked() {
                acts.select_day = Some(date);
            }
        }
    });

    // Column separators across header and body.
    let stroke = Stroke::new(1.0, pal.border);
    for c in 1..7 {
        painter.vline(rect.left() + c as f32 * col_w, rect.y_range(), stroke);
    }
    painter.hline(rect.x_range(), rect.top() + HDR, stroke);
    painter.rect_stroke(rect, theme::radius(), stroke, StrokeKind::Inside);
    if let Some(i) = drop_col {
        let r = Rect::from_min_size(egui::pos2(rect.left() + i as f32 * col_w, rect.top()), egui::vec2(col_w, rect.height()));
        painter.rect_stroke(r.shrink(0.5), 2, Stroke::new(2.0, pal.accent), StrokeKind::Inside);
    }
    sel_rect
}

/// A two-line task card in the week board.
fn card(ui: &mut egui::Ui, st: &mut AppState, e: &Entry, r: Rect, date: NaiveDate, pal: &Palette, acts: &mut Acts) {
    let eid = EId::new(("cal_card", e.id, e.ghost, date));
    let sense = if e.ghost { Sense::click() } else { Sense::click_and_drag() };
    let resp = ui.interact(r, eid, sense);
    let check_r = Rect::from_center_size(egui::pos2(r.left() + 14.0, r.top() + 13.0), egui::vec2(18.0, 18.0));
    let check = (!e.ghost).then(|| ui.interact(check_r, eid.with("check"), Sense::click()));
    let dragging = !e.ghost && resp.dragged();
    {
        let Some(t) = task_at(st, e.idx, e.id) else { return };
        let lk = look(ui, st, t, e.ghost, pal);
        let alpha = if dragging { 0.35 } else { 1.0 };
        let text_x = r.left() + 26.0;
        let w = r.right() - text_x - 6.0;
        let title = line(ui, &[(&t.title, fmt(FontId::proportional(13.0), fade(lk.text, alpha), lk.strike, e.ghost))], w);
        let time = match (e.ghost, t.due_time) {
            (true, Some(tm)) => format!("↻ {}", widgets::friendly_time(tm)),
            (true, None) => "↻ Repeats".to_string(),
            (false, Some(tm)) => widgets::friendly_time(tm),
            (false, None) => "All day".to_string(),
        };
        let list_name = st.store.list(t.list).map(|l| l.name.as_str()).unwrap_or("");
        let small = FontId::proportional(11.0);
        let meta = line(
            ui,
            &[
                (&time, fmt(small.clone(), fade(lk.time, alpha), false, false)),
                (if list_name.is_empty() { "" } else { "    " }, fmt(small.clone(), fade(pal.muted, alpha), false, false)),
                (list_name, fmt(small, fade(pal.muted, alpha), false, false)),
            ],
            w,
        );
        if ui.is_rect_visible(r) {
            let p = ui.painter();
            let hover = resp.hovered() && !dragging;
            let fill = if hover { pal.card_hover } else { pal.card };
            let outline = if lk.outline == Stroke::NONE || e.ghost { Stroke::new(1.0, pal.border) } else { lk.outline };
            p.rect(r, 6, fade(fill, alpha), Stroke::new(outline.width, fade(outline.color, alpha)), StrokeKind::Inside);
            p.rect_filled(
                Rect::from_min_size(r.min, egui::vec2(3.0, r.height())),
                CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 },
                fade(lk.bar, alpha),
            );
            // Completion circle.
            if !e.ghost {
                let hovered = check.as_ref().is_some_and(|c| c.hovered());
                let c = check_r.center();
                if e.done {
                    p.circle_filled(c, 6.5, fade(pal.ok, alpha));
                    p.text(c, Align2::CENTER_CENTER, "✔", FontId::proportional(9.0), Color32::WHITE);
                } else {
                    let col = if hovered { pal.ok } else { pal.muted };
                    p.circle_stroke(c, 6.0, Stroke::new(1.3, fade(col, alpha)));
                    if hovered {
                        p.text(c, Align2::CENTER_CENTER, "✔", FontId::proportional(9.0), pal.ok);
                    }
                }
            }
            p.galley(egui::pos2(text_x, r.top() + 5.0), title, lk.text);
            p.galley(egui::pos2(text_x, r.top() + 23.0), meta, pal.muted);
        }
        if dragging {
            let g = line(ui, &[(&t.title, fmt(FontId::proportional(12.0), ui.visuals().text_color(), false, false))], 220.0);
            drag_preview(ui.ctx(), g, lk.bar, pal);
        }
    }
    if let Some(c) = check {
        let tip = if e.done { "Mark not done" } else { "Complete" };
        if c.on_hover_text(tip).clicked() {
            acts.toggle_done = Some(e.id);
        }
    }
    if !e.ghost {
        resp.dnd_set_drag_payload(DragTask(e.id));
    }
    let ghost_day = if e.ghost { Some(date) } else { None };
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_ui(|ui| task_tooltip(ui, st, e.id, ghost_day));
    if resp.clicked() {
        acts.select_task = Some(e.id);
        acts.select_day = Some(date);
    }
    resp.context_menu(|ui| views::task_context_menu(ui, st, e.id));
}

// ---------------------------------------------------------------------------
// Unscheduled tray & quick-add popup
// ---------------------------------------------------------------------------

/// Most chips shown in the tray (the rest are counted; use the filter).
const TRAY_MAX: usize = 150;

fn unscheduled_tray(ui: &mut egui::Ui, st: &mut AppState, count: usize, scope: Scope, pal: &Palette, acts: &mut Acts) {
    let title = RichText::new(format!("Unscheduled ({count})")).color(pal.muted);
    let out = egui::CollapsingHeader::new(title).id_salt("cal_unscheduled").default_open(false).show(ui, |ui| {
        if count == 0 {
            ui.label(RichText::new("Every task in this view has a date. Drop a task here to remove its date.").small().color(pal.muted));
            return;
        }
        // Collected only while open.
        let needle = st.filter.trim().to_lowercase();
        let show_done = show_done(st);
        let mut items: Vec<(bool, u8, i64, usize, Id)> = st
            .store
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                // The Calendar shows every undated task, as its count says.
                let planner = scope == Scope::Planner;
                let shown = if planner { !t.is_done() } else { (show_done || !t.is_done()) && st.in_selection(t) && t.matches(&needle) };
                t.due.is_none() && shown
            })
            .map(|(i, t)| (t.is_done(), priority_rank(t.priority), t.order, i, t.id))
            .collect();
        items.sort_unstable();
        let total = items.len();
        items.truncate(TRAY_MAX);
        egui::ScrollArea::vertical().id_salt("cal_unscheduled_scroll").max_height(84.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                for &(_, _, _, idx, id) in &items {
                    let w = match task_at(st, idx, id) {
                        Some(t) => {
                            let g = line(ui, &[(&t.title, fmt(FontId::proportional(12.0), Color32::WHITE, false, false))], 200.0);
                            (g.size().x + 16.0).clamp(48.0, 216.0)
                        }
                        None => continue,
                    };
                    let (_, r) = ui.allocate_space(egui::vec2(w, CHIP_H + 2.0));
                    chip(ui, st, (idx, id, false), r, None, false, pal, acts);
                }
                if total > items.len() {
                    ui.label(RichText::new(format!("+{} more (use the filter)", total - items.len())).small().color(pal.muted));
                }
            });
        });
    });
    let h = out.header_response;
    if h.dnd_hover_payload::<DragTask>().is_some() {
        ui.painter().rect_stroke(h.rect.expand(1.0), 4, Stroke::new(2.0, pal.accent), StrokeKind::Inside);
    }
    if let Some(p) = released::<DragTask>(&h) {
        acts.drop = Some((p.0, None));
    }
    h.on_hover_text("Tasks without a due date. Drag one onto a day to schedule it, or drop a task here to remove its date.");
}

fn quick_add_popup(ctx: &egui::Context, st: &mut AppState, cs: &mut CalState, pal: &Palette) {
    let Some(mut qa) = cs.quick_add.take() else { return };
    let mut keep = true;
    let mut submit = false;
    let area = egui::Area::new(EId::new("cal_quick_add"))
        .order(Order::Foreground)
        .fixed_pos(qa.pos)
        .constrain(true)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(250.0);
                ui.label(RichText::new(format!("New task for {}", qa.day.format("%A, %b %-d"))).small().color(pal.muted));
                let te = ui.add(
                    egui::TextEdit::singleline(&mut qa.text).hint_text("Task title (e.g. \u{201c}Lab report 2pm\u{201d})").desired_width(f32::INFINITY),
                );
                if qa.fresh {
                    te.request_focus();
                }
                if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    keep = false;
                }
                ui.horizontal(|ui| {
                    if ui.add_enabled(!qa.text.trim().is_empty(), egui::Button::new("Add")).clicked() {
                        submit = true;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                    ui.label(RichText::new("Enter to add, Esc to cancel").small().color(pal.muted));
                });
            });
        });
    if !qa.fresh && area.response.clicked_elsewhere() {
        keep = false;
    }
    if submit && add_task_on(st, qa.day, &qa.text).is_some() {
        keep = false;
    }
    if keep {
        qa.fresh = false;
        cs.quick_add = Some(qa);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_add_schedules_only_future_default_reminders() {
        let mut h = crate::views::kanban::harness::Harness::new("calendar_default_reminder", show);
        let day = d(2026, 11, 25);
        h.st.now = day.and_hms_opt(9, 50, 0).unwrap();
        h.st.settings.default_reminder_min = Some(15);
        for (entry, expected) in [
            ("Early seminar 9am", None),
            ("Lab 10am", None),
            ("Class 11am", day.and_hms_opt(10, 45, 0)),
        ] {
            let id = add_task_on(&mut h.st, day, entry).unwrap();
            assert_eq!(h.st.store.task(id).unwrap().reminder, expected, "{entry}");
        }
    }

    #[test]
    fn dragging_month_chip_reschedules_the_task_and_its_reminder() {
        let mut h = crate::views::kanban::harness::Harness::new("calendar_month_drop", show);
        let today = model::today();
        let start = month_grid_start(today, h.st.settings.week_starts_monday);
        let due = add_days(start, 11);
        let target = add_days(start, 17);
        let list = h.st.store.inbox_id();
        h.st.selection = Selection::List(list);
        let id = h.st.store.add_task(list, "Submit field notes");
        let task = h.st.store.task_mut(id).unwrap();
        task.due = Some(due);
        task.reminder = due.and_hms_opt(8, 30, 0);
        task.reminder_fired = true;

        h.frames(3);
        let chip = h.rect(EId::new(("cal_chip", id, false, Some(due))));
        let cell = h.rect(EId::new("cal_month").with(17usize));
        h.drag(chip.center(), cell.center());

        let updated = h.st.store.task(id).unwrap();
        assert_eq!(updated.due, Some(target));
        assert_eq!(updated.reminder, target.and_hms_opt(8, 30, 0));
        assert!(!updated.reminder_fired);
        assert!(h.has_widget(EId::new(("cal_chip", id, false, Some(target)))));
    }
    use crate::model::{RecurUnit, Recurrence};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn occ(due: NaiveDate, rule: Recurrence, from: NaiveDate, until: NaiveDate) -> Vec<NaiveDate> {
        let mut v = Vec::new();
        occurrences_in_range(due, &rule, from, until, &mut v);
        v
    }

    #[test]
    fn week_start_both_conventions() {
        // 2026-11-20 is a Friday.
        assert_eq!(week_start(d(2026, 11, 20), true), d(2026, 11, 16));
        assert_eq!(week_start(d(2026, 11, 20), false), d(2026, 11, 15));
        // A Monday / Sunday is its own week start.
        assert_eq!(week_start(d(2026, 11, 16), true), d(2026, 11, 16));
        assert_eq!(week_start(d(2026, 11, 15), false), d(2026, 11, 15));
        // Sunday in a Monday-first week belongs to the previous Monday.
        assert_eq!(week_start(d(2026, 11, 22), true), d(2026, 11, 16));
    }

    #[test]
    fn month_grid_start_dates() {
        // November 2026 starts on a Sunday.
        assert_eq!(month_grid_start(d(2026, 11, 20), true), d(2026, 10, 26));
        assert_eq!(month_grid_start(d(2026, 11, 20), false), d(2026, 11, 1));
        // February 2026 starts on a Sunday and fits 4 weeks exactly.
        assert_eq!(month_grid_start(d(2026, 2, 14), false), d(2026, 2, 1));
        // June 2026 starts on a Monday.
        assert_eq!(month_grid_start(d(2026, 6, 30), true), d(2026, 6, 1));
        // Year boundary: January 2027 starts on a Friday.
        assert_eq!(month_grid_start(d(2027, 1, 1), true), d(2026, 12, 28));
    }

    #[test]
    fn grid_always_covers_the_whole_month() {
        for monday in [true, false] {
            for y in 2024..=2027 {
                for m in 1..=12 {
                    let (start, n) = visible_range(CalMode::Month, d(y, m, 15), monday);
                    assert_eq!(n, MONTH_DAYS);
                    let first = d(y, m, 1);
                    let last = model::add_months(first, 1) - Duration::days(1);
                    assert!(in_range(first, start, n), "{y}-{m}");
                    assert!(in_range(last, start, n), "{y}-{m}");
                    let wd = if monday { start.weekday().num_days_from_monday() } else { start.weekday().num_days_from_sunday() };
                    assert_eq!(wd, 0);
                    // The first row always contains the 1st.
                    assert!((first - start).num_days() < 7);
                }
            }
        }
    }

    #[test]
    fn visible_range_week_and_in_range() {
        let (s, n) = visible_range(CalMode::Week, d(2026, 11, 20), true);
        assert_eq!((s, n), (d(2026, 11, 16), 7));
        assert!(in_range(d(2026, 11, 22), s, n));
        assert!(!in_range(d(2026, 11, 23), s, n));
        assert!(!in_range(d(2026, 11, 15), s, n));
    }

    #[test]
    fn shifting_periods_clamps_month_ends() {
        assert_eq!(shift_period(CalMode::Month, d(2026, 1, 31), 1), d(2026, 2, 28));
        assert_eq!(shift_period(CalMode::Month, d(2026, 3, 31), -1), d(2026, 2, 28));
        assert_eq!(shift_period(CalMode::Month, d(2026, 12, 15), 1), d(2027, 1, 15));
        assert_eq!(shift_period(CalMode::Week, d(2026, 12, 29), 1), d(2027, 1, 5));
        assert_eq!(shift_period(CalMode::Week, d(2026, 1, 3), -1), d(2025, 12, 27));
    }

    #[test]
    fn titles() {
        assert_eq!(month_title(d(2026, 11, 20)), "November 2026");
        assert_eq!(week_title(d(2026, 11, 16)), "Nov 16 \u{2013} 22, 2026");
        assert_eq!(week_title(d(2026, 11, 30)), "Nov 30 \u{2013} Dec 6, 2026");
        assert_eq!(week_title(d(2026, 12, 28)), "Dec 28, 2026 \u{2013} Jan 3, 2027");
        assert_eq!(iso_week(d(2026, 11, 16), true), 47);
        assert_eq!(iso_week(d(2026, 11, 15), false), 47);
        assert_eq!(weekday_names(false)[0], "Sun");
        assert_eq!(weekday_names(true)[6], "Sun");
    }

    #[test]
    fn daily_occurrences_in_range() {
        let r = Recurrence::simple(1, RecurUnit::Day);
        let v = occ(d(2026, 11, 20), r, d(2026, 11, 16), d(2026, 11, 23));
        assert_eq!(v, vec![d(2026, 11, 21), d(2026, 11, 22)]);
        // `from` after due: earlier occurrences are skipped.
        let v = occ(d(2026, 11, 20), r, d(2026, 11, 22), d(2026, 11, 23));
        assert_eq!(v, vec![d(2026, 11, 22)]);
        // Due at or after `until`: nothing.
        assert!(occ(d(2026, 11, 23), r, d(2026, 11, 16), d(2026, 11, 23)).is_empty());
        // Empty range.
        assert!(occ(d(2026, 11, 1), r, d(2026, 11, 20), d(2026, 11, 20)).is_empty());
    }

    #[test]
    fn long_overdue_daily_task_still_projects() {
        // Due 400 days ago; 60 plain steps would never reach the range.
        let r = Recurrence::simple(1, RecurUnit::Day);
        let from = d(2026, 11, 20);
        let v = occ(from - Duration::days(400), r, from, from + Duration::days(42));
        assert_eq!(v.len(), 42);
        assert_eq!(v[0], from);
        assert_eq!(*v.last().unwrap(), from + Duration::days(41));
        // Every 3 days stays on the original cadence.
        let r3 = Recurrence::simple(3, RecurUnit::Day);
        let due = d(2025, 1, 1);
        let v = occ(due, r3, from, from + Duration::days(42));
        assert!(!v.is_empty());
        assert!(v.iter().all(|x| (*x - due).num_days() % 3 == 0));
        assert!(v.windows(2).all(|w| (w[1] - w[0]).num_days() == 3));
    }

    #[test]
    fn overdue_after_completion_task_projects_from_today() {
        let mut h = crate::views::kanban::harness::Harness::new("calendar_completion_based_ghosts", show);
        let list = h.st.store.inbox_id();
        h.st.selection = Selection::List(list);
        h.st.today = d(2026, 11, 24);
        let id = h.st.store.add_task(list, "Water plants");
        let task = h.st.store.task_mut(id).unwrap();
        task.due = Some(d(2026, 11, 2));
        task.recurrence = Some(Recurrence { from_completion: true, ..Recurrence::simple(3, RecurUnit::Day) });
        let visible = gather(&h.st, h.st.today, 7, Scope::Tasks);
        let days: Vec<_> = visible.entries.iter().filter(|e| e.id == id && e.ghost).map(|e| e.day).collect();
        assert_eq!(days, [3, 6]);
    }

    #[test]
    fn weekly_mask_fast_forward_matches_plain_chaining() {
        // Every 2 weeks on Mon+Thu, due long ago: the fast-forwarded projection
        // must agree with naive chaining inside the range.
        let r = Recurrence { every: 2, unit: RecurUnit::Week, weekdays: 0b1001, from_completion: false };
        let due = d(2025, 3, 5); // a Wednesday (not itself a selected weekday)
        let from = d(2026, 10, 26);
        let until = from + Duration::days(42);
        let fast = occ(due, r, from, until);
        let mut naive = Vec::new();
        let mut cur = due;
        loop {
            cur = r.next_after(cur);
            if cur >= until {
                break;
            }
            if cur >= from {
                naive.push(cur);
            }
        }
        assert_eq!(fast, naive);
        assert!(!fast.is_empty());
        assert!(fast.iter().all(|x| matches!(x.weekday(), Weekday::Mon | Weekday::Thu)));
    }

    #[test]
    fn monthly_occurrences_clamp_month_ends() {
        let r = Recurrence::simple(1, RecurUnit::Month);
        // Jan 31 → Feb 28 (2026 is not a leap year) → Mar 28 (chained like completion).
        let v = occ(d(2026, 1, 31), r, d(2026, 1, 1), d(2026, 4, 30));
        assert_eq!(v, vec![d(2026, 2, 28), d(2026, 3, 28), d(2026, 4, 28)]);
        // Leap year.
        let v = occ(d(2028, 1, 31), r, d(2028, 2, 1), d(2028, 3, 1));
        assert_eq!(v, vec![d(2028, 2, 29)]);
        // Yearly from Feb 29.
        let y = Recurrence::simple(1, RecurUnit::Year);
        let v = occ(d(2024, 2, 29), y, d(2025, 1, 1), d(2026, 1, 1));
        assert_eq!(v, vec![d(2025, 2, 28)]);
    }

    #[test]
    fn projection_skips_old_occurrences_before_capping_output() {
        let r = Recurrence::simple(1, RecurUnit::Month);
        assert_eq!(occ(d(2016, 1, 31), r, d(2026, 11, 1), d(2026, 12, 1)), vec![d(2026, 11, 28)]);
        let v = occ(d(2026, 11, 19), Recurrence::simple(1, RecurUnit::Day), d(2026, 11, 20), d(2027, 6, 1));
        assert_eq!(v.len(), GHOST_ITER_CAP);
    }

    #[test]
    fn extreme_dates_do_not_panic() {
        let r = Recurrence::simple(u16::MAX, RecurUnit::Year);
        let max = NaiveDate::MAX;
        assert!(occ(max - Duration::days(1), r, d(2026, 1, 1), max).is_empty());
        let r = Recurrence::simple(1, RecurUnit::Day);
        assert_eq!(occ(NaiveDate::MIN, r, d(2026, 1, 1), d(2026, 2, 1)).len(), 31);
        assert_eq!(add_days(NaiveDate::MAX, 5), NaiveDate::MAX);
        assert_eq!(week_start(NaiveDate::MIN, true), NaiveDate::MIN);
        let _ = shift_period(CalMode::Month, NaiveDate::MAX, 1);
    }

    #[test]
    fn reschedule_shifts_reminder_and_start() {
        let mut t = Task::new(1, 1, "x");
        t.due = Some(d(2026, 11, 20));
        t.due_time = NaiveTime::from_hms_opt(9, 30, 0);
        t.reminder = Some(d(2026, 11, 20).and_hms_opt(9, 0, 0).unwrap());
        t.reminder_fired = true;
        t.start = Some(d(2026, 11, 18));
        assert!(reschedule(&mut t, d(2026, 11, 25)));
        assert_eq!(t.due, Some(d(2026, 11, 25)));
        assert_eq!(t.due_time, NaiveTime::from_hms_opt(9, 30, 0));
        assert_eq!(t.reminder, Some(d(2026, 11, 25).and_hms_opt(9, 0, 0).unwrap()));
        assert!(!t.reminder_fired);
        assert_eq!(t.start, Some(d(2026, 11, 23)));
        // Same day: no change.
        assert!(!reschedule(&mut t, d(2026, 11, 25)));
        // Backwards works too.
        assert!(reschedule(&mut t, d(2026, 11, 1)));
        assert_eq!(t.reminder, Some(d(2026, 11, 1).and_hms_opt(9, 0, 0).unwrap()));
    }

    #[test]
    fn reschedule_unscheduled_task_and_unschedule() {
        let mut t = Task::new(1, 1, "x");
        let rem = d(2026, 11, 1).and_hms_opt(8, 0, 0).unwrap();
        t.reminder = Some(rem);
        assert!(reschedule(&mut t, d(2026, 11, 30)));
        assert_eq!(t.due, Some(d(2026, 11, 30)));
        assert_eq!(t.reminder, Some(rem)); // no previous date: nothing to shift by
        t.due_time = NaiveTime::from_hms_opt(10, 0, 0);
        assert!(unschedule(&mut t));
        assert_eq!((t.due, t.due_time), (None, None));
        assert!(!unschedule(&mut t));
    }

    #[test]
    fn time_tokens() {
        let hm = |h, m| NaiveTime::from_hms_opt(h, m, 0);
        assert_eq!(parse_time_token("9am"), hm(9, 0));
        assert_eq!(parse_time_token("9:30PM"), hm(21, 30));
        assert_eq!(parse_time_token("12pm"), hm(12, 0));
        assert_eq!(parse_time_token("12am"), hm(0, 0));
        assert_eq!(parse_time_token("9.15am"), hm(9, 15));
        assert_eq!(parse_time_token("14:05"), hm(14, 5));
        assert_eq!(parse_time_token("0:00"), hm(0, 0));
        for bad in ["10", "3.14", "13pm", "0am", "25:00", "9:5", "9:60", "", "am", "pm", ":30", "1:2:3", "１pm", "9:30x"] {
            assert_eq!(parse_time_token(bad), None, "{bad}");
        }
    }

    #[test]
    fn splitting_times_from_titles() {
        let hm = |h, m| NaiveTime::from_hms_opt(h, m, 0);
        assert_eq!(split_time("Dentist 3pm"), ("Dentist".into(), hm(15, 0)));
        assert_eq!(split_time("Call mom at 9:30am"), ("Call mom".into(), hm(9, 30)));
        assert_eq!(split_time("Call mom @ 9:30am"), ("Call mom".into(), hm(9, 30)));
        assert_eq!(split_time("Lecture @14:00"), ("Lecture".into(), hm(14, 0)));
        assert_eq!(split_time("2pm standup"), ("standup".into(), hm(14, 0)));
        assert_eq!(split_time("Read 1984"), ("Read 1984".into(), None));
        assert_eq!(split_time("Chapter 3.14"), ("Chapter 3.14".into(), None));
        assert_eq!(split_time("  3pm  "), ("3pm".into(), None)); // nothing would be left
        assert_eq!(split_time("at 3pm"), ("at".into(), hm(15, 0)));
        assert_eq!(split_time("Größe prüfen 8am"), ("Größe prüfen".into(), hm(8, 0)));
        assert_eq!(split_time(""), (String::new(), None));
    }

    #[test]
    fn cal_state_navigation() {
        let today = d(2026, 11, 20);
        let mut cs = CalState::new(today);
        cs.go(1, true);
        assert_eq!(cs.anchor, d(2026, 12, 20));
        assert_eq!(cs.selected, d(2026, 12, 20));
        cs.go_today(today);
        // Selecting an adjacent-month cell keeps the month.
        cs.select(d(2026, 12, 3), true);
        assert_eq!(cs.anchor, today);
        assert_eq!(cs.selected, d(2026, 12, 3));
        // Keyboard moves follow into the next month.
        cs.select_follow(d(2026, 12, 4), true);
        assert_eq!(cs.anchor.month(), 12);
        // Going back from a selection that would be hidden picks a visible day.
        let mut cs = CalState::new(today);
        cs.select(d(2026, 10, 26), true); // first cell of the Nov grid
        cs.go(1, true); // Dec grid starts Nov 30
        assert!(cs.visible(cs.selected, true));
        // Switching to week shows the selected day's week.
        cs.set_mode(CalMode::Week);
        assert!(cs.visible(cs.selected, true));
        assert_eq!(cs.range(true).1, 7);
    }

    #[test]
    fn follows_the_date_overnight() {
        let mut cs = CalState::new(d(2026, 11, 22));
        cs.set_mode(CalMode::Week);
        cs.follow_today(d(2026, 11, 23), true); // Sunday → Monday, new week
        assert_eq!(cs.selected, d(2026, 11, 23));
        assert!(cs.visible(d(2026, 11, 23), true));
        // A deliberately selected other day is left alone.
        cs.select(d(2026, 11, 25), true);
        cs.follow_today(d(2026, 11, 24), true);
        assert_eq!(cs.selected, d(2026, 11, 25));
    }

    #[test]
    fn entry_ordering() {
        let t = |h| NaiveTime::from_hms_opt(h, 0, 0);
        let e = |time, ghost, done, prio| Entry { day: 0, idx: 0, id: 1, ghost, done, time, prio, order: 0, event: None };
        let mut v = [e(t(9), false, false, 3), e(None, false, true, 3), e(t(8), true, false, 3), e(None, false, false, 0)];
        v.sort_by_key(Entry::key);
        // All-day open first, then by time (ghost at 8 before real at 9), done last.
        assert_eq!(v[0].time, None);
        assert!(!v[0].done);
        assert_eq!(v[1].time, t(8));
        assert_eq!(v[2].time, t(9));
        assert!(v[3].done);
    }
}

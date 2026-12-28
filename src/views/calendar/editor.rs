//! Creating and editing events.
//!
//! * The quick popup takes one line, the way the task quick-add does:
//!   "Biology 9–10:15am every mon wed until dec 12 @Classes". A time range
//!   sets the start and end, a single time starts an event of the default
//!   length, and no time makes it all day. The same popup can add a task due
//!   at that moment instead.
//! * The editor panel edits the selected event with the clone / compare /
//!   write-back pattern, so the store is only marked dirty by real changes.
//!   A repeating event is edited as a whole series; a single occurrence is
//!   changed by dragging it in the calendar.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use eframe::egui::{self, Align, Color32, Key, Layout, Order, Pos2, RichText, Sense, Stroke};

use super::{parse_time_token, planner};
use crate::events::{self, Event};
use crate::history::events::{changed_fields, Field};
use crate::icons::{self, Icon};
use crate::model::{Id, RecurUnit, Recurrence};
use crate::state::{AppState, ConfirmAction, EventRef};
use crate::textbox::{self, TextBox};
use crate::theme::{self, Palette};
use crate::views::history;
use crate::widgets;

/// The editor panel's close button.
pub const CLOSE_ID: &str = "magnetite.event.close";
const TITLE_ID: &str = "magnetite.event.title";
const PLACE_ID: &str = "magnetite.event.place";
const LINK_ID: &str = "magnetite.event.link";
const NOTES_ID: &str = "magnetite.event.notes";
const HISTORY_ID: &str = "magnetite.event.history";
pub const POPUP_ID: &str = "magnetite.new_event";
const POPUP_TEXT_ID: &str = "magnetite.new_event.text";
const WEEKDAY_LETTERS: [&str; 7] = ["M", "T", "W", "T", "F", "S", "S"];

// ===========================================================================
// Quick entry
// ===========================================================================

/// Where a new event starts out: a slot in the grid, a day, or "next hour".
#[derive(Clone, Debug)]
pub struct NewAt {
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub all_day: bool,
    /// Where the popup appears.
    pub pos: Pos2,
    text: String,
    calendar: Option<Id>,
    as_task: bool,
    /// First frame: focus the field and ignore the click that opened it.
    fresh: bool,
}

impl NewAt {
    pub fn timed(start: NaiveDateTime, end: NaiveDateTime, pos: Pos2) -> Self {
        Self { start, end: end.max(start), all_day: false, pos, text: String::new(), calendar: None, as_task: false, fresh: true }
    }

    pub fn all_day(day: NaiveDate, pos: Pos2) -> Self {
        let start = day.and_time(NaiveTime::MIN);
        Self { all_day: true, ..Self::timed(start, start + Duration::days(1), pos) }
    }
}

/// What a line of text describes.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub title: String,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub all_day: bool,
    pub repeat: Option<Recurrence>,
    pub until: Option<NaiveDate>,
    /// Typed after `@`.
    pub calendar: Option<String>,
}

/// Read a quick-entry line against the slot it was typed into. Dates are
/// read relative to that slot's day, so "3pm" stays on the day it was typed
/// into and "every mon" starts from there.
pub fn parse_event(text: &str, at: &NewAt, monday: bool, default_min: u32) -> Option<Draft> {
    let day = at.start.date();
    let (rest, range) = split_range(text.trim());
    let (rest, until) = split_until(&rest, day, monday);
    let mut p = crate::quickadd::parse_entry(&rest, day, monday);
    if at.all_day && range.is_none() && p.due_time.is_none() && p.estimate_min.is_some() {
        // All-day entries have no length to set: keep the words.
        let kept = crate::quickadd::keep_words(&rest, &p.words_for(crate::quickadd::Detail::Estimate));
        p = crate::quickadd::parse_entry(&kept, day, monday);
    }
    let title = p.title.trim().to_string();
    if title.is_empty() {
        return None;
    }
    let date = p.due.unwrap_or(day);
    let typed_len = p.estimate_min.map(|m| Duration::minutes(i64::from(m)));
    let slot = (at.end - at.start).max(Duration::minutes(5));
    let (mut start, mut end, all_day) = if let Some((a, b)) = range {
        let end = if b > a { date.and_time(b) } else { date.and_time(b) + Duration::days(1) };
        (date.and_time(a), end, false)
    } else if let Some(t) = p.due_time {
        let len = typed_len.unwrap_or(if at.all_day {
            Duration::minutes(i64::from(default_min))
        } else {
            slot
        });
        (date.and_time(t), date.and_time(t) + len, false)
    } else if at.all_day {
        (date.and_time(NaiveTime::MIN), date.and_time(NaiveTime::MIN) + Duration::days(1), true)
    } else {
        let s = date.and_time(at.start.time());
        (s, s + typed_len.unwrap_or(slot), false)
    };
    let repeat = p.recurrence.map(|r| Recurrence { from_completion: false, ..r });
    // A weekly class on Mon and Wed starts on the first of those days.
    if let Some(r) = repeat.filter(|r| r.unit == RecurUnit::Week && r.weekdays & 0x7f != 0) {
        for _ in 0..7 {
            if r.weekdays & (1 << start.weekday().num_days_from_monday()) != 0 {
                break;
            }
            start += Duration::days(1);
            end += Duration::days(1);
        }
    }
    Some(Draft { title, start, end, all_day, repeat, until: until.filter(|_| repeat.is_some()), calendar: p.list })
}

/// Take a time range ("9-10:15am", "2pm to 3:30pm", "from 9 to 10am") out
/// of the text. Bare numbers ("pages 10-12") are not times.
fn split_range(text: &str) -> (String, Option<(NaiveTime, NaiveTime)>) {
    let words: Vec<&str> = text.split_whitespace().collect();
    let joined = |skip: std::ops::RangeInclusive<usize>| {
        let mut from = *skip.start();
        // "at 9-10am", "from 9 to 10am": the connector goes too.
        if from > 0 && matches!(words[from - 1].to_ascii_lowercase().as_str(), "at" | "from" | "@") {
            from -= 1;
        }
        words.iter().enumerate().filter(|(i, _)| *i < from || *i > *skip.end()).map(|(_, w)| *w).collect::<Vec<_>>().join(" ")
    };
    for i in 0..words.len() {
        let w = words[i].trim_start_matches('@');
        if let Some((a, b)) = w.split_once(['-', '\u{2013}', '\u{2014}']) {
            if let Some(r) = range(a, b) {
                return (joined(i..=i), Some(r));
            }
        }
        if i + 2 < words.len() && matches!(words[i + 1].to_ascii_lowercase().as_str(), "-" | "\u{2013}" | "\u{2014}" | "to" | "till") {
            if let Some(r) = range(w, words[i + 2]) {
                return (joined(i..=i + 2), Some(r));
            }
        }
    }
    (text.to_string(), None)
}

fn range(a: &str, b: &str) -> Option<(NaiveTime, NaiveTime)> {
    let (a, b) = (a.trim().to_ascii_lowercase(), b.trim().trim_end_matches([',', '.', ';']).to_ascii_lowercase());
    let half = |s: &str| {
        if s.ends_with("pm") {
            Some(true)
        } else if s.ends_with("am") {
            Some(false)
        } else {
            None
        }
    };
    let marked = |s: &str| half(s).is_some() || s.contains(':');
    if a.is_empty() || b.is_empty() || !(marked(&a) || marked(&b)) {
        return None;
    }
    let tb = clock(&b, half(&a))?;
    let ta = clock(&a, half(&b))?;
    if ta < tb {
        return Some((ta, tb));
    }
    // "11-1pm" means from 11am.
    if half(&a).is_none() && half(&b) == Some(true) {
        let morning = clock(&a, Some(false))?;
        if morning < tb {
            return Some((morning, tb));
        }
    }
    // Both ends written out in full: past midnight ("22:00-02:00").
    (marked(&a) && marked(&b) && ta != tb).then_some((ta, tb))
}

/// A clock time; a bare hour ("9") takes the other end's am/pm, or reads as
/// a 24-hour time when neither end has one.
fn clock(s: &str, half: Option<bool>) -> Option<NaiveTime> {
    if let Some(t) = parse_time_token(s) {
        return Some(t);
    }
    if !s.bytes().all(|b| b.is_ascii_digit() || b == b':') {
        return None;
    }
    match half {
        Some(pm) => parse_time_token(&format!("{s}{}", if pm { "pm" } else { "am" })),
        None if !s.contains(':') => parse_time_token(&format!("{s}:00")),
        None => None,
    }
}

/// Take "until <date>" off a repeating entry.
fn split_until(text: &str, day: NaiveDate, monday: bool) -> (String, Option<NaiveDate>) {
    let parse = |text: &str| crate::quickadd::parse_entry(text, day, monday);
    let words: Vec<&str> = text.split_whitespace().collect();
    let ends = |w: &&str| ["until", "till", "through", "thru"].iter().any(|n| w.eq_ignore_ascii_case(n));
    let Some(pos) = words.iter().position(ends) else { return (text.to_string(), None) };
    // The longest run of words that is only a date (the parser then gives the
    // text back as the title). What follows, such as "@Classes" or "for 2
    // hours", belongs to the whole entry.
    let tail = &words[pos + 1..];
    let found = (1..=tail.len().min(8)).rev().find_map(|n| {
        let date = tail[..n].join(" ");
        let p = parse(&date);
        let only_date = p.title == date && p.sources.iter().all(|s| s.0 == crate::quickadd::Detail::Due);
        p.due.filter(|_| only_date).map(|d| (d, n))
    });
    let Some((until, n)) = found else { return (text.to_string(), None) };
    let mut rest = [&words[..pos], &tail[n..]].concat();
    if parse(&rest.join(" ")).recurrence.is_none() {
        // "weekly lab until dec 16": here the word before a noun is the repeat.
        let Some(rule) = words[..pos].iter().position(|w| crate::quickadd::is_frequency(&w.to_lowercase())) else {
            return (text.to_string(), None);
        };
        let word = rest.remove(rule);
        rest.push(word);
        if parse(&rest.join(" ")).recurrence.is_none() {
            return (text.to_string(), None);
        }
    }
    (rest.join(" "), Some(until))
}

/// Create the event described by `text` in `at`'s slot. Returns its id.
pub fn add_from_text(st: &mut AppState, at: NewAt, text: &str, calendar: Option<Id>) -> Option<Id> {
    let d = parse_event(text, &at, st.settings.week_starts_monday, st.settings.calendar_event_minutes)?;
    let named = d.calendar.as_deref().and_then(|n| {
        st.events.calendars.iter().find(|c| !c.read_only() && c.name.eq_ignore_ascii_case(n.trim())).map(|c| c.id)
    });
    let cal = named.or(calendar).unwrap_or_else(|| st.events.writable_default());
    let mut e = Event::new(cal, d.title.clone(), d.start, d.end);
    e.all_day = d.all_day;
    e.repeat = d.repeat;
    e.repeat_until = d.until;
    e.alert_min = st.settings.calendar_alert_min;
    // Occurrences already under way don't alert.
    e.alerted = Some(st.now);
    let id = st.events.insert(e);
    st.events.default_calendar = cal;
    let when = if d.all_day {
        widgets::friendly_date(d.start.date(), st.today)
    } else {
        format!("{}, {}", widgets::friendly_date(d.start.date(), st.today), events::time_range(d.start, d.end, false))
    };
    st.toast_ok(format!("Added \u{201c}{}\u{201d} ({when})", widgets::ellipsize(&d.title, 40)));
    Some(id)
}

/// The floating "new event" popup (`st.cal.new_event`).
pub fn new_event_popup(ctx: &egui::Context, st: &mut AppState, pal: &Palette) {
    let Some(mut na) = st.cal.new_event.take() else { return };
    let mut keep = true;
    let mut submit = false;
    let mut details = false;
    let monday = st.settings.week_starts_monday;
    let preview = parse_event(if na.text.trim().is_empty() { "x" } else { &na.text }, &na, monday, st.settings.calendar_event_minutes);
    let cal = na.calendar.unwrap_or_else(|| st.events.writable_default());
    let calendars: Vec<(Id, String, Color32)> =
        st.events.calendars_sorted().iter().filter(|c| !c.read_only()).map(|c| (c.id, c.name.clone(), theme::rgb(c.color))).collect();
    let tasks_on = st.settings.tasks_section;
    let area = egui::Area::new(crate::split::id(POPUP_ID)).order(Order::Foreground).fixed_pos(na.pos).constrain(true).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_width(300.0);
            ui.horizontal(|ui| {
                if tasks_on {
                    let mut task = na.as_task;
                    let opts = [(false, "Event", "A class or appointment with a start and end".to_owned()), (true, "Task", "A task due at this time".to_owned())];
                    if widgets::segmented(ui, &mut task, &opts, false) {
                        na.as_task = task;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let when = match &preview {
                        Some(d) if !na.as_task && d.all_day => d.start.format("%a, %b %-d").to_string(),
                        Some(d) if !na.as_task => format!("{}, {}", d.start.format("%a, %b %-d"), events::time_range(d.start, d.end, false)),
                        _ if na.all_day => na.start.format("%a, %b %-d").to_string(),
                        _ => format!("{}, due {}", na.start.format("%a, %b %-d"), widgets::friendly_time(na.start.time())),
                    };
                    ui.add(egui::Label::new(RichText::new(when).small().color(pal.muted)).truncate());
                });
            });
            ui.add_space(4.0);
            let hint = if na.as_task { "Task title, e.g. \u{201c}Lab report\u{201d}" } else { "Title, e.g. \u{201c}Biology 9\u{2013}10:15am every mon wed\u{201d}" };
            let te = ui.add(TextBox::new(egui::TextEdit::singleline(&mut na.text).id(crate::split::id(POPUP_TEXT_ID)).hint_text(hint).desired_width(f32::INFINITY)));
            if na.fresh {
                te.request_focus();
            }
            if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                submit = true;
            }
            if let Some(r) = preview.as_ref().and_then(|d| d.repeat.map(|r| (r, d.until))).filter(|_| !na.as_task && !na.text.trim().is_empty()) {
                let until = r.1.map(|u| format!(" until {}", u.format("%b %-d"))).unwrap_or_default();
                ui.label(RichText::new(format!("{}{until}", r.0.describe())).small().color(pal.muted));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if !na.as_task {
                    let current = calendars.iter().find(|c| c.0 == cal).map(|c| (c.1.clone(), c.2)).unwrap_or_default();
                    egui::ComboBox::from_id_salt("magnetite.new_event.calendar")
                        .selected_text(dot_text(&current.0, current.1, ui))
                        .width(130.0)
                        .truncate()
                        .show_ui(ui, |ui| {
                            for (id, name, color) in &calendars {
                                if ui.add(egui::Button::selectable(*id == cal, dot_text(name, *color, ui))).clicked() {
                                    na.calendar = Some(*id);
                                }
                            }
                        });
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = RichText::new("Add").color(crate::widgets::contrast_text(pal.accent));
                    if ui.add_enabled(!na.text.trim().is_empty(), egui::Button::new(label).fill(pal.accent)).clicked() {
                        submit = true;
                    }
                    if !na.as_task && ui.button("More options").on_hover_text("Add it and open all its details").clicked() {
                        details = true;
                    }
                });
            });
        });
    });
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        keep = false;
    }
    if !na.fresh && area.response.clicked_elsewhere() && !submit && !details {
        keep = false;
    }
    if submit || details {
        let text = if na.text.trim().is_empty() { "New event".to_string() } else { na.text.clone() };
        if na.as_task {
            if let Some(id) = super::add_task_on(st, na.start.date(), &text) {
                // A grid slot gives the task its time unless the text named one.
                if !na.all_day && st.store.task(id).is_some_and(|t| t.due_time.is_none()) {
                    super::set_due(st, id, na.start.date(), Some(na.start.time()));
                }
                keep = false;
            }
        } else if let Some(id) = add_from_text(st, na.clone(), &text, Some(cal)) {
            if details {
                let at = st.events.event(id).map(|e| e.start);
                st.select_event(id, at);
                ctx.memory_mut(|m| m.request_focus(crate::split::id(TITLE_ID)));
            }
            keep = false;
        }
    }
    if keep {
        na.fresh = false;
        st.cal.new_event = Some(na);
    }
}

fn dot_text(name: &str, color: Color32, ui: &egui::Ui) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append("\u{25cf}  ", 0.0, egui::TextFormat::simple(egui::FontId::proportional(12.0), color));
    job.append(name, 0.0, egui::TextFormat::simple(egui::FontId::proportional(14.0), ui.visuals().text_color()));
    job
}

// ===========================================================================
// Editor panel
// ===========================================================================

/// The right-side panel for `st.selected_event`.
pub fn panel(ui: &mut egui::Ui, st: &mut AppState) {
    let Some(sel) = st.selected_event else { return };
    let Some(orig) = st.events.event(sel.id).cloned() else {
        st.selected_event = None;
        return;
    };
    let pal = theme::palette(ui, &st.settings);
    let read_only = st.events.is_read_only(orig.calendar);
    let mut e = orig.clone();
    let mut close = false;
    let mut delete = false;
    let mut archive = false;
    let mut duplicate = false;
    let mut ask = None;
    // The History section belongs to the event it was opened on.
    let history_id = crate::split::id(HISTORY_ID);
    let (_, mut history) = ui
        .data(|d| d.get_temp::<(Id, history::Section)>(history_id))
        .filter(|(id, _)| *id == sel.id && !read_only)
        .unwrap_or((sel.id, Default::default()));
    if history.open {
        st.event_history.load_view(&orig);
    }
    egui::ScrollArea::vertical().id_salt("magnetite.event.scroll").auto_shrink([false, false]).show(ui, |ui| {
        crate::views::beside_scroll_bar(ui);
        ui.add_space(4.0);
        // Header: calendar and close.
        ui.horizontal(|ui| {
            if read_only {
                let cal = st.events.calendar(e.calendar);
                let (name, color) = cal.map(|c| (c.name.clone(), theme::rgb(c.color))).unwrap_or_default();
                ui.label(dot_text(&name, color, ui));
            } else {
                calendar_combo(ui, st, &mut e);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::button_with_id(ui, crate::split::id(CLOSE_ID), Icon::Close, false, "Close (Esc)").clicked() {
                    close = true;
                }
            });
        });
        ui.add_space(6.0);
        if read_only {
            read_only_view(ui, st, &e, sel.at, &pal);
            return;
        }
        // While the title is being edited it may be empty for a moment (clear
        // it and type a new one); the event keeps its last non-empty title.
        let title_id = crate::split::id(TITLE_ID);
        let draft_id = title_id.with(("draft", sel.id));
        let focused = ui.memory(|m| m.has_focus(title_id));
        let mut text = if focused { ui.data(|d| d.get_temp::<String>(draft_id)) } else { None }.unwrap_or_else(|| e.title.clone());
        let out = TextBox::title(egui::TextEdit::singleline(&mut text)
            .id(title_id)
            .font(egui::FontId::proportional(18.0))
            .hint_text("Event title")
            .desired_width(f32::INFINITY))
            .show(ui);
        crate::spell::field(ui, &out, &mut text);
        let title = out.response.response;
        if !text.trim().is_empty() {
            e.title.clone_from(&text);
        }
        if title.has_focus() {
            ui.data_mut(|d| d.insert_temp(draft_id, text));
        } else {
            ui.data_mut(|d| d.remove::<String>(draft_id));
        }
        ui.add_space(8.0);
        times(ui, st, &mut e, &pal);
        ui.add_space(4.0);
        repeat_editor(ui, st, &mut e, &pal);
        ui.add_space(4.0);
        row(ui, Icon::Bell, "Alert", &pal, |ui| alert_combo(ui, &mut e));
        ui.add_space(8.0);
        let in_use = ui.memory(|m| [PLACE_ID, LINK_ID, NOTES_ID].iter().any(|id| m.has_focus(crate::split::id(id))));
        textbox::card(ui, in_use, |ui| extras(ui, st, &mut e, &pal));
        ui.add_space(10.0);
        ui.separator();
        ui.horizontal(|ui| {
            if icons::button(ui, Icon::Archive, false, if e.repeat.is_some() { "Archive entire series" } else { "Archive event" }).clicked() {
                archive = true;
            }
            history.button(ui, "event");
            if icons::button(ui, Icon::Stack, false, "Duplicate").on_hover_text("A copy of this event, one week later").clicked() {
                duplicate = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if e.repeat.is_some() { "Delete\u{2026}" } else { "Delete" };
                if ui.add(egui::Button::new(RichText::new(label).color(pal.danger))).clicked() {
                    delete = true;
                }
            });
        });
        if history.open {
            ui.separator();
            ask = history.show(ui, &pal, st.today, st.event_history.view(&orig), &e, changed_fields, Field::label, |v, f| old_value(st, v, f));
        }
    });
    if !read_only && e != orig {
        // Only real edits reach the store (and the disk).
        e.title = crate::model::clean_name(&e.title, &orig.title);
        // A new start, alert or rule asks again; a new end alone doesn't.
        if e.start != orig.start || e.alert_min != orig.alert_min || e.repeat != orig.repeat {
            e.alerted = Some(st.now);
        }
        if e.calendar != orig.calendar {
            st.events.default_calendar = e.calendar;
        }
        if let Some(dst) = st.events.event_mut(sel.id) {
            *dst = e;
        }
    }
    match ask {
        // Restored on top of this frame's edits, which it keeps as a version.
        Some(history::Ask::Restore(i)) => {
            history = Default::default();
            restore(ui.ctx(), st, &orig, sel, i);
        }
        Some(history::Ask::Clear) => st.confirm = Some(history::confirm_clear("event", ConfirmAction::ClearEventHistory(sel.id))),
        None => {}
    }
    ui.data_mut(|d| d.insert_temp(history_id, (sel.id, history)));
    if duplicate {
        if let Some(mut copy) = st.events.event(sel.id).cloned() {
            copy.shift(Duration::weeks(1));
            copy.uid = String::new();
            copy.alerted = Some(st.now);
            let id = st.events.insert(copy);
            st.select_event(id, None);
        }
    }
    if archive {
        crate::archive::quick(st, &[crate::archive::Key::Active(crate::archive::Kind::Events, sel.id)]);
    }
    if delete {
        planner::change_event(st, sel.id, sel.at.unwrap_or(orig.start), planner::Change::Delete);
    }
    if close {
        st.selected_event = None;
    }
}

/// Bring back version `i` of the event's loaded history.
fn restore(ctx: &egui::Context, st: &mut AppState, event: &Event, sel: EventRef, i: usize) {
    let Some(Ok(versions)) = st.event_history.view(event) else { return };
    let Some(version) = versions.get(i).cloned() else { return };
    match st.event_history.restore(&mut st.events, sel.id, &version.item) {
        Ok(()) => {
            // The fields' cursors and undo belong to the replaced text, and
            // the occurrence picked may not exist anymore.
            forget_fields(ctx);
            let at = sel.at.filter(|at| st.events.event(sel.id).is_some_and(|e| e.occurs_at(*at)));
            st.selected_event = Some(EventRef { at: at.or_else(|| st.events.event(sel.id).map(|e| e.start)), ..sel });
            st.toast_ok(history::restored_text(version.at, st.today));
        }
        Err(e) => st.toast_err(format!("Could not restore this version: {e}")),
    }
}

/// How a field read in an earlier version.
fn old_value(st: &AppState, v: &Event, field: Field) -> String {
    let or_none = |s: &str| if s.is_empty() { "None".to_owned() } else { s.to_owned() };
    let day = |d: NaiveDate| history::date_label(d, st.today);
    match field {
        Field::Title => v.title.clone(),
        Field::Calendar => st.events.calendar(v.calendar).map_or_else(|| "A calendar that was deleted (stays in this one)".into(), |c| c.name.clone()),
        Field::When => old_time(v, st.today),
        Field::Repeat => {
            let until = v.repeat_until.map(|u| format!(" until {}", day(u))).unwrap_or_default();
            v.repeat.map_or_else(|| "Doesn\u{2019}t repeat".into(), |r| format!("{}{until}", r.describe()))
        }
        Field::Skipped if v.skip.is_empty() => "None".into(),
        Field::Skipped => v.skip.iter().map(|d| day(*d)).collect::<Vec<_>>().join("\n"),
        Field::Alert => events::alert_label(v.alert_min),
        Field::Place => or_none(&v.location),
        Field::Link => or_none(&v.url),
        Field::Notes => or_none(&v.notes),
    }
}

/// The date once: the times of an event over several days name it themselves.
fn old_time(v: &Event, today: NaiveDate) -> String {
    let range = events::time_range(v.start, v.end, v.all_day);
    if v.start.year() == today.year() && range.starts_with(&v.start.format("%b %-d").to_string()) {
        return range;
    }
    format!("{}, {range}", history::date_label(v.start.date(), today))
}

/// Drop the text fields' cursors, undo and spelling menus.
fn forget_fields(ctx: &egui::Context) {
    for id in [TITLE_ID, PLACE_ID, LINK_ID, NOTES_ID].map(crate::split::id) {
        ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
        crate::spell::forget(ctx, id);
    }
}

/// Place, link and notes: often empty, so they share one card instead of
/// being three empty boxes.
fn extras(ui: &mut egui::Ui, st: &mut AppState, e: &mut Event, pal: &Palette) {
    /// Room for the icon before each line.
    const ICON: f32 = 26.0;
    ui.spacing_mut().item_spacing.y = 0.0;
    let line = |ui: &mut egui::Ui, icon: Icon, tip: &str, edit: TextBox<'_>, below: f32| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let height = ui.text_style_height(&egui::TextStyle::Body) + textbox::margin(ui).sum().y;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ICON, height), Sense::hover());
            icons::paint(ui.painter(), rect.center() - egui::vec2(4.0, 0.0), icon, pal.muted);
            resp.on_hover_text(tip);
            let room = egui::Margin { left: 0, right: 0, ..textbox::margin(ui) };
            let width = (ui.available_width() - below).max(60.0);
            ui.allocate_ui_with_layout(egui::vec2(width, height), Layout::top_down(Align::Min), |ui| edit.margin(room).show(ui)).inner
        })
        .inner
    };
    let place = egui::TextEdit::singleline(&mut e.location).id(crate::split::id(PLACE_ID)).hint_text("Add a room, building or address").desired_width(f32::INFINITY);
    line(ui, Icon::Pin, "Place", TextBox::in_card(place), 0.0);
    textbox::card_line(ui, ICON);
    ui.horizontal_top(|ui| {
        let open = crate::ics::safe_link(&e.url);
        let link = egui::TextEdit::singleline(&mut e.url).id(crate::split::id(LINK_ID)).hint_text("Add a meeting or course link").desired_width(f32::INFINITY);
        line(ui, Icon::Link, "Link", TextBox::in_card(link), if open.is_some() { 56.0 } else { 0.0 });
        if let Some(url) = open {
            if ui.button("Open").on_hover_text(&url).clicked() {
                if let Err(err) = crate::feeds::open_link(&url) {
                    st.toast_err(err);
                }
            }
        }
    });
    textbox::card_line(ui, ICON);
    let notes = egui::TextEdit::multiline(&mut e.notes).id(crate::split::id(NOTES_ID)).hint_text("Add notes").desired_rows(3).desired_width(f32::INFINITY);
    let out = line(ui, Icon::Text, "Notes", TextBox::in_card(notes), 0.0);
    crate::spell::field(ui, &out, &mut e.notes);
}

/// One labelled property row with an icon.
fn row(ui: &mut egui::Ui, icon: Icon, tip: &str, pal: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal_top(|ui| {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, 24.0), Sense::hover());
        icons::paint(ui.painter(), rect.center(), icon, pal.muted);
        resp.on_hover_text(tip);
        ui.vertical(add);
    });
}

fn calendar_combo(ui: &mut egui::Ui, st: &AppState, e: &mut Event) {
    let calendars: Vec<(Id, String, Color32)> =
        st.events.calendars_sorted().iter().filter(|c| !c.read_only()).map(|c| (c.id, c.name.clone(), theme::rgb(c.color))).collect();
    let current = calendars.iter().find(|c| c.0 == e.calendar).map(|c| (c.1.clone(), c.2)).unwrap_or_default();
    egui::ComboBox::from_id_salt("magnetite.event.calendar").selected_text(dot_text(&current.0, current.1, ui)).width(170.0).truncate().show_ui(ui, |ui| {
        for (id, name, color) in &calendars {
            if ui.add(egui::Button::selectable(*id == e.calendar, dot_text(name, *color, ui))).clicked() {
                e.calendar = *id;
            }
        }
    });
}

/// All day, start and end.
fn times(ui: &mut egui::Ui, st: &AppState, e: &mut Event, pal: &Palette) {
    let today = st.today;
    let monday = st.settings.week_starts_monday;
    let len = e.duration();
    row(ui, Icon::Clock, "When", pal, |ui| {
        let mut all_day = e.all_day;
        if ui.checkbox(&mut all_day, "All day").changed() {
            e.all_day = all_day;
            if all_day {
                let first = e.start.date();
                let last = (e.end - Duration::seconds(1)).date().max(first);
                e.start = first.and_time(NaiveTime::MIN);
                e.end = last.and_time(NaiveTime::MIN) + Duration::days(1);
            } else {
                let hour = NaiveTime::from_hms_opt((u32::from(st.settings.calendar_day_start) + 1).min(22), 0, 0).unwrap_or(NaiveTime::MIN);
                e.start = e.start.date().and_time(hour);
                e.end = e.start + Duration::minutes(i64::from(st.settings.calendar_event_minutes));
            }
        }
        // Starts: moving the start keeps the length.
        ui.horizontal(|ui| {
            ui.add_sized([40.0, 20.0], egui::Label::new(RichText::new("Starts").color(pal.muted)));
            let mut day = Some(e.start.date());
            if widgets::date_picker_button(ui, "magnetite.event.start_day", &mut day, today, monday) {
                if let Some(d) = day {
                    e.start = d.and_time(e.start.time());
                    e.end = e.start + len;
                }
            }
            if !e.all_day {
                let mut t = e.start.time();
                if time_select(ui, "magnetite.event.start_time", &mut t, None) {
                    e.start = e.start.date().and_time(t);
                    e.end = e.start + len;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.add_sized([40.0, 20.0], egui::Label::new(RichText::new("Ends").color(pal.muted)));
            // An all-day event's end is the midnight after its last day.
            let shown_end = if e.all_day { e.end - Duration::days(1) } else { e.end };
            let mut day = Some(shown_end.date());
            if widgets::date_picker_button(ui, "magnetite.event.end_day", &mut day, today, monday) {
                if let Some(d) = day {
                    e.end = if e.all_day { d.and_time(NaiveTime::MIN) + Duration::days(1) } else { d.and_time(e.end.time()) };
                }
            }
            if !e.all_day {
                let mut t = e.end.time();
                let from = (e.end.date() == e.start.date()).then(|| e.start.time());
                if time_select(ui, "magnetite.event.end_time", &mut t, from) {
                    e.end = e.end.date().and_time(t);
                }
            }
        });
        if e.end < e.start || (e.all_day && e.end <= e.start) {
            e.end = if e.all_day { e.start + Duration::days(1) } else { e.start + Duration::minutes(15) };
        }
    });
}

fn repeat_editor(ui: &mut egui::Ui, st: &AppState, e: &mut Event, pal: &Palette) {
    row(ui, Icon::Repeat, "Repeat", pal, |ui| {
        let label = |u: Option<RecurUnit>| match u {
            None => "Doesn\u{2019}t repeat",
            Some(RecurUnit::Day) => "Daily",
            Some(RecurUnit::Week) => "Weekly",
            Some(RecurUnit::Month) => "Monthly",
            Some(RecurUnit::Year) => "Yearly",
        };
        let current = e.repeat.map(|r| r.unit);
        egui::ComboBox::from_id_salt("magnetite.event.repeat").selected_text(label(current)).width(150.0).show_ui(ui, |ui| {
            for u in [None, Some(RecurUnit::Day), Some(RecurUnit::Week), Some(RecurUnit::Month), Some(RecurUnit::Year)] {
                if ui.selectable_label(current == u, label(u)).clicked() && current != u {
                    e.repeat = u.map(|unit| {
                        let mut r = Recurrence::simple(1, unit);
                        if unit == RecurUnit::Week {
                            r.weekdays = 1 << e.start.weekday().num_days_from_monday();
                        }
                        r
                    });
                    if e.repeat.is_none() {
                        e.repeat_until = None;
                        e.skip.clear();
                    }
                }
            }
        });
        let Some(mut rule) = e.repeat else { return };
        ui.horizontal(|ui| {
            ui.label(RichText::new("Every").color(pal.muted));
            let unit = match rule.unit {
                RecurUnit::Day => "day",
                RecurUnit::Week => "week",
                RecurUnit::Month => "month",
                RecurUnit::Year => "year",
            };
            let mut every = rule.every;
            ui.add(crate::textbox::Number(egui::DragValue::new(&mut every).range(1..=99).speed(0.1)));
            ui.label(RichText::new(if every == 1 { unit.to_string() } else { format!("{unit}s") }).color(pal.muted));
            rule.every = every.max(1);
        });
        if rule.unit == RecurUnit::Week {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for (i, letter) in WEEKDAY_LETTERS.iter().enumerate() {
                    let on = rule.weekdays & (1 << i) != 0;
                    let r = weekday_toggle(ui, letter, on, pal);
                    let names = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
                    if r.on_hover_text(names[i]).clicked() {
                        let mask = rule.weekdays ^ (1 << i);
                        // At least one day stays on.
                        if mask & 0x7f != 0 {
                            rule.weekdays = mask;
                        }
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Until").color(pal.muted));
            let mut until = e.repeat_until;
            if widgets::date_picker_button(ui, "magnetite.event.until", &mut until, st.today, st.settings.week_starts_monday) {
                e.repeat_until = until.map(|u| u.max(e.start.date()));
            }
            if e.repeat_until.is_none() {
                ui.label(RichText::new("forever").small().color(pal.muted));
            }
        });
        if !e.skip.is_empty() {
            ui.horizontal(|ui| {
                let n = e.skip.len();
                ui.label(RichText::new(format!("{n} date{} skipped", if n == 1 { "" } else { "s" })).small().color(pal.muted));
                if ui.small_button("Restore").on_hover_text("Bring back deleted occurrences").clicked() {
                    e.skip.clear();
                }
            });
        }
        ui.label(RichText::new("Changes here apply to every occurrence. Drag one in the calendar to move only that one.").small().color(pal.muted));
        // The first occurrence falls on a chosen weekday.
        if rule.unit == RecurUnit::Week && rule.weekdays & 0x7f != 0 {
            for _ in 0..7 {
                if rule.weekdays & (1 << e.start.weekday().num_days_from_monday()) != 0 {
                    break;
                }
                e.start += Duration::days(1);
                e.end += Duration::days(1);
            }
        }
        e.repeat = Some(rule);
    });
}

fn weekday_toggle(ui: &mut egui::Ui, letter: &str, on: bool, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), Sense::click());
    let p = ui.painter();
    if on {
        p.circle_filled(rect.center(), 11.0, pal.accent);
    } else {
        p.circle_stroke(rect.center(), 11.0, Stroke::new(1.0, if resp.hovered() { pal.accent } else { pal.border }));
    }
    let color = if on { crate::widgets::contrast_text(pal.accent) } else { ui.visuals().text_color() };
    p.text(rect.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(12.0), color);
    resp
}

fn alert_combo(ui: &mut egui::Ui, e: &mut Event) {
    egui::ComboBox::from_id_salt("magnetite.event.alert").selected_text(events::alert_label(e.alert_min)).width(150.0).show_ui(ui, |ui| {
        if ui.selectable_label(e.alert_min.is_none(), "None").clicked() {
            e.alert_min = None;
        }
        for m in events::ALERT_CHOICES {
            if ui.selectable_label(e.alert_min == Some(m), events::alert_label(Some(m))).clicked() {
                e.alert_min = Some(m);
            }
        }
    });
}

fn read_only_view(ui: &mut egui::Ui, st: &mut AppState, e: &Event, at: Option<NaiveDateTime>, pal: &Palette) {
    ui.label(RichText::new(&e.title).font(egui::FontId::proportional(18.0)));
    let start = at.unwrap_or(e.start);
    let day = start.format("%A, %B %-d, %Y").to_string();
    ui.label(format!("{day}\n{}", events::time_range(start, start + e.duration(), e.all_day)));
    if let Some(r) = e.repeat {
        let until = e.repeat_until.map(|u| format!(" until {}", u.format("%b %-d, %Y"))).unwrap_or_default();
        ui.label(RichText::new(format!("{}{until}", r.describe())).color(pal.muted));
    }
    if !e.location.is_empty() {
        row(ui, Icon::Pin, "Place", pal, |ui| {
            ui.add(egui::Label::new(&e.location).selectable(true).wrap());
        });
    }
    if let Some(url) = crate::ics::safe_link(&e.url) {
        row(ui, Icon::Link, "Link", pal, |ui| {
            if ui.link(widgets::ellipsize(&url, 48)).on_hover_text(&url).clicked() {
                if let Err(err) = crate::feeds::open_link(&url) {
                    st.toast_err(err);
                }
            }
        });
    }
    if !e.notes.is_empty() {
        row(ui, Icon::Text, "Notes", pal, |ui| {
            ui.add(egui::Label::new(&e.notes).selectable(true).wrap());
        });
    }
    ui.add_space(10.0);
    ui.label(RichText::new("From a subscribed calendar, so it can\u{2019}t be changed here. Right-click it to copy it into one of your calendars.").small().color(pal.muted));
}

/// The time typed into a time list. On a 12-hour clock one without am or pm
/// stays in the half of the day `current` is in: "5:30" over 3pm is 5:30pm.
/// 12 is noon, as in quick add.
fn typed_time(text: &str, current: NaiveTime) -> Option<NaiveTime> {
    let s = text.trim().to_ascii_lowercase().replace(' ', "");
    if !widgets::clock_24h() && s.ends_with(|c: char| c.is_ascii_digit()) {
        let half = if current.hour() >= 12 || s.starts_with("12") { "pm" } else { "am" };
        if let Some(t) = parse_time_token(&format!("{s}{half}")) {
            return Some(t);
        }
    }
    clock(&s, None)
}

/// A time button that opens a list in 15-minute steps (and takes typing).
/// `from` adds each choice's length from that time ("10:15am  1h 15m").
pub fn time_select(ui: &mut egui::Ui, id_salt: &str, value: &mut NaiveTime, from: Option<NaiveTime>) -> bool {
    time_combo(ui, egui::ComboBox::from_id_salt(id_salt).width(84.0), id_salt, value, from)
}

/// [`time_select`] with a combo box of the caller's own look.
pub fn time_combo(ui: &mut egui::Ui, combo: egui::ComboBox, id_salt: &str, value: &mut NaiveTime, from: Option<NaiveTime>) -> bool {
    let mut changed = false;
    let id = ui.make_persistent_id(id_salt);
    let opened = ui.data(|d| d.get_temp::<bool>(id.with("open")).is_some());
    let inner = combo
        .selected_text(widgets::friendly_time(*value))
        .height(f32::INFINITY)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            ui.set_min_width(150.0);
            let mut typed = ui.data(|d| d.get_temp::<String>(id.with("typed"))).unwrap_or_default();
            // Above the list, so it stays in view and takes what is typed right after opening.
            let r = ui.add(TextBox::new(egui::TextEdit::singleline(&mut typed).hint_text("Type a time").desired_width(140.0)));
            if !opened {
                r.request_focus();
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                if let Some(t) = typed_time(&typed, *value) {
                    *value = t;
                    changed = true;
                    typed.clear();
                    ui.close();
                }
            }
            ui.data_mut(|d| d.insert_temp(id.with("typed"), typed));
            ui.separator();
            egui::ScrollArea::vertical().max_height(230.0).show(ui, |ui| {
                for i in 0..96u32 {
                    let Some(t) = NaiveTime::from_hms_opt(i / 4, (i % 4) * 15, 0) else { continue };
                    if from.is_some_and(|f| t <= f) {
                        continue;
                    }
                    let mut label = widgets::friendly_time(t);
                    if let Some(f) = from {
                        label.push_str(&format!("   {}", crate::quickadd::format_minutes(((t - f).num_minutes()) as u32)));
                    }
                    let near = (i64::from(value.num_seconds_from_midnight() / 60) - i64::from(i * 15)).abs() < 15;
                    let r = ui.selectable_label(t == *value, label);
                    if near && !opened {
                        r.scroll_to_me(Some(Align::Center));
                    }
                    if r.clicked() {
                        *value = t;
                        changed = true;
                        ui.close();
                    }
                }
            });
        });
    if inner.inner.is_some() {
        ui.data_mut(|d| d.insert_temp(id.with("open"), true));
    } else if opened {
        ui.data_mut(|d| {
            d.remove::<bool>(id.with("open"));
            d.remove::<String>(id.with("typed"));
        });
    }
    changed
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }
    fn dt(y: i32, m: u32, day: u32, h: u32, mi: u32) -> NaiveDateTime {
        d(y, m, day).and_hms_opt(h, mi, 0).unwrap()
    }
    fn slot() -> NewAt {
        NewAt::timed(dt(2026, 12, 2, 13, 0), dt(2026, 12, 2, 14, 0), Pos2::ZERO)
    }
    fn parse(text: &str, at: &NewAt) -> Draft {
        parse_event(text, at, true, 60).unwrap_or_else(|| panic!("{text}"))
    }

    #[test]
    fn an_earlier_time_names_its_date_once() {
        let today = d(2026, 12, 1);
        let time = |start, end, all_day| {
            let mut e = Event::new(1, "Trip", start, end);
            e.all_day = all_day;
            old_time(&e, today)
        };
        let (start, midnight) = (dt(2026, 12, 2, 9, 0), dt(2026, 12, 2, 0, 0));
        assert!(time(start, dt(2026, 12, 2, 10, 0), false).starts_with("Wed, Dec 2, 9"));
        assert!(time(start, dt(2026, 12, 4, 17, 0), false).starts_with("Dec 2, 9am \u{2013} Dec 4"));
        assert_eq!(time(midnight, dt(2026, 12, 3, 0, 0), true), "Wed, Dec 2, All day");
        assert_eq!(time(midnight, dt(2026, 12, 5, 0, 0), true), "Dec 2 \u{2013} Dec 4");
        assert!(time(dt(2027, 1, 4, 9, 0), dt(2027, 1, 6, 9, 0), false).starts_with("Mon, Jan 4, 2027, "));
    }

    #[test]
    fn typed_times_follow_the_clock() {
        let t = |h, m| NaiveTime::from_hms_opt(h, m, 0);
        let (three_pm, nine_am) = (t(15, 0).unwrap(), t(9, 0).unwrap());
        assert_eq!(typed_time("5:30", three_pm), t(17, 30));
        assert_eq!(typed_time("5:30", nine_am), t(5, 30));
        assert_eq!(typed_time("5", three_pm), t(17, 0));
        assert_eq!(typed_time(" 5:30 AM ", three_pm), t(5, 30));
        assert_eq!(typed_time("12", three_pm), t(12, 0));
        assert_eq!(typed_time("12:30", nine_am), t(12, 30));
        assert_eq!(typed_time("12:30am", three_pm), t(0, 30));
        assert_eq!(typed_time("17:20", nine_am), t(17, 20));
        assert_eq!(typed_time("0:15", three_pm), t(0, 15));
        assert_eq!(typed_time("soon", three_pm), None);
        assert_eq!(typed_time("", three_pm), None);
        widgets::set_clock_24h(true);
        assert_eq!(typed_time("5:30", three_pm), t(5, 30));
        assert_eq!(typed_time("5:30pm", nine_am), t(17, 30));
        widgets::set_clock_24h(false);
    }

    #[test]
    fn time_ranges_set_start_and_end() {
        let day = NewAt::all_day(d(2026, 12, 2), Pos2::ZERO);
        let x = parse("Biology 9-10:15am", &day);
        assert_eq!((x.title.as_str(), x.start, x.end, x.all_day), ("Biology", dt(2026, 12, 2, 9, 0), dt(2026, 12, 2, 10, 15), false));
        let x = parse("Lab from 2pm to 4:30pm", &day);
        assert_eq!((x.title.as_str(), x.start, x.end), ("Lab", dt(2026, 12, 2, 14, 0), dt(2026, 12, 2, 16, 30)));
        let x = parse("Seminar 11-12:30pm", &day);
        assert_eq!((x.start, x.end), (dt(2026, 12, 2, 11, 0), dt(2026, 12, 2, 12, 30)));
        let x = parse("Shift 22:00 - 02:00", &day);
        assert_eq!((x.start, x.end), (dt(2026, 12, 2, 22, 0), dt(2026, 12, 3, 2, 0)));
        // Page numbers are not times.
        let x = parse("Read pages 10-12", &day);
        assert_eq!((x.title.as_str(), x.all_day), ("Read pages 10-12", true));
    }

    #[test]
    fn single_times_dates_and_slots() {
        // No time in a grid slot: the slot's times.
        let x = parse("Office hours", &slot());
        assert_eq!((x.start, x.end), (dt(2026, 12, 2, 13, 0), dt(2026, 12, 2, 14, 0)));
        // A single time keeps the slot's length.
        let x = parse("Dentist 3pm", &slot());
        assert_eq!((x.title.as_str(), x.start, x.end), ("Dentist", dt(2026, 12, 2, 15, 0), dt(2026, 12, 2, 16, 0)));
        // A date and time typed into an all-day slot: the default length.
        let day = NewAt::all_day(d(2026, 12, 2), Pos2::ZERO);
        let x = parse("Advisor meeting fri 10am", &day);
        assert_eq!((x.start, x.end), (dt(2026, 12, 4, 10, 0), dt(2026, 12, 4, 11, 0)));
        assert!(parse_event("   ", &day, true, 60).is_none());
    }

    #[test]
    fn typed_lengths_nights_and_names() {
        let sat = d(2026, 12, 5);
        let slot = NewAt::timed(sat.and_hms_opt(14, 0, 0).unwrap(), sat.and_hms_opt(15, 0, 0).unwrap(), Pos2::ZERO);
        let day = NewAt::all_day(sat, Pos2::ZERO);
        let x = parse("Study session for 2 hours", &slot);
        assert_eq!((x.title.as_str(), x.start, x.end), ("Study session", dt(2026, 12, 5, 14, 0), dt(2026, 12, 5, 16, 0)));
        let x = parse("Study session for 2 hours", &day);
        assert_eq!((x.title.as_str(), x.all_day), ("Study session for 2 hours", true));
        // The night of the slot's day ends the next morning.
        for text in ["party tonight at 1", "party sat night at 1"] {
            assert_eq!(parse(text, &slot).start, dt(2026, 12, 6, 1, 0), "{text}");
        }
        assert_eq!(parse("Class from 2pm", &day).title, "Class");
        // Entries have no priority, so the words are the name.
        assert_eq!(parse("High priority bug triage 3pm", &slot).title, "High priority bug triage");
    }

    #[test]
    fn weekly_classes_with_an_end_date() {
        let day = NewAt::all_day(d(2026, 12, 1), Pos2::ZERO);
        let x = parse("Chemistry 1-2:15pm every mon wed until dec 16 @Classes", &day);
        assert_eq!(x.title, "Chemistry");
        let r = x.repeat.unwrap();
        assert_eq!((r.unit, r.weekdays), (RecurUnit::Week, 0b101));
        assert_eq!(x.until, Some(d(2026, 12, 16)));
        assert_eq!(x.calendar.as_deref(), Some("Classes"));
        // Begins on the first chosen weekday on or after the slot's day (a Tuesday): Wednesday.
        assert_eq!((x.start, x.end), (dt(2026, 12, 2, 13, 0), dt(2026, 12, 2, 14, 15)));
        // The repeat can come before the name, and words after the end date still count.
        let x = parse("daily standup 9am until dec 4", &day);
        assert_eq!((x.title.as_str(), x.until), ("standup", Some(d(2026, 12, 4))));
        assert_eq!(x.repeat.map(|r| r.unit), Some(RecurUnit::Day));
        let x = parse("Lab every mon 2pm until dec 16 for 2 hours", &day);
        assert_eq!((x.title.as_str(), x.until), ("Lab", Some(d(2026, 12, 16))));
        assert_eq!((x.start, x.end), (dt(2026, 12, 7, 14, 0), dt(2026, 12, 7, 16, 0)));
        let x = parse("Yoga daily 9am until dec 4 Room 5", &day);
        assert_eq!((x.title.as_str(), x.until), ("Yoga Room 5", Some(d(2026, 12, 4))));
        assert_eq!(x.repeat.map(|r| r.unit), Some(RecurUnit::Day));
        let x = parse("weekly lab until dec 16 Room 5", &day);
        assert_eq!((x.title.as_str(), x.until), ("lab Room 5", Some(d(2026, 12, 16))));
        let x = parse("biweekly lab 2pm until dec 16", &day);
        assert_eq!((x.title.as_str(), x.until, x.repeat.map(|r| r.every)), ("lab", Some(d(2026, 12, 16)), Some(2)));
        let x = parse("Weekly Report every mon until dec 16", &day);
        assert_eq!((x.title.as_str(), x.until), ("Weekly Report", Some(d(2026, 12, 16))));
        // "until" without a repeat stays in the title.
        let x = parse("Wait until noon", &day);
        assert!(x.until.is_none());
    }
}

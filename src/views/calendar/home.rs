//! The Calendar home page: the days ahead as a list, with the tasks that
//! need a day beside them. What it shows and in which order is chosen on
//! the page itself (`crate::home`) or in Settings > Layout.
//!
//! It gathers the same entries as the planner (`super::gather`), so hidden
//! calendars and "Task due dates" count here too.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use eframe::egui::text::TextFormat;
use eframe::egui::{self, pos2, vec2, CursorIcon, FontId, Key, Modifiers, Rect, RichText, Sense};

use super::{add_days, gather, planner, CalMode, CalState, Entry, Gathered, Scope};
use crate::customize::{CalendarHome, HomeSection, LayoutItem};
use crate::home::{self, Due, TaskLook};
use crate::model::{Id, Smart, Task};
use crate::state::{priority_rank, AppState, Section, Selection};
use crate::theme::Palette;
use crate::widgets;

/// Days shown under "Next 7 days", and after them under "In 8 to 30 days".
const WEEK: usize = 7;
const LATER: usize = 23;
/// Entries of a day, and tasks beside the days, shown before "Show all".
const FEW: usize = 6;
/// Room for the time at the start of a row.
const TIME_W: f32 = 68.0;
/// The same beside the tasks, where there is less of it.
const SIDE_TIME_W: f32 = 54.0;

pub(super) fn show(ui: &mut egui::Ui, st: &mut AppState, cs: &mut CalState, pal: &Palette) {
    let enter = keyboard(ui.ctx(), st, cs);
    if enter || std::mem::take(&mut st.cal.request_new_event) {
        let pos = ui.max_rect().center_top() + vec2(-130.0, 90.0);
        st.cal.new_event = Some(planner::default_new(st, st.today, pos));
    }
    home::page(ui, "calendar_home", |ui| {
        let date = st.today.format("%A, %B %-d").to_string();
        let mut buttons = |ui: &mut egui::Ui, st: &mut AppState| {
            if let Some(mode) = planner::mode_switch(ui, None) {
                cs.go_today(st.today);
                cs.set_mode(mode);
                planner::set_home(st, false);
            }
            let add = ui.add(widgets::primary(ui, "New event")).on_hover_text("Add an event today (Enter)");
            if add.clicked() {
                st.cal.new_event = Some(planner::default_new(st, st.today, add.rect.left_bottom() + vec2(-160.0, 6.0)));
            }
        };
        home::header::<CalendarHome>(ui, st, "Calendar", &date, pal, Some(&mut buttons));
        let shown: Vec<CalendarHome> = st.settings.calendar_home.shown::<CalendarHome>().into_iter().filter(|s| s.available(&st.settings)).collect();
        let has = |s| shown.contains(&s);
        let days = if has(CalendarHome::Later) { 1 + WEEK + LATER } else { 1 + WEEK };
        let g = gather(st, st.today, days, Scope::Planner);
        let (overdue, undated) = to_place(st, has(CalendarHome::Overdue), has(CalendarHome::Undated), &home::lingering(ui));
        let plan = if has(CalendarHome::Plan) && super::planner_shows_tasks(st) { crate::views::home::planned(st) } else { Vec::new() };
        let sections: Vec<CalendarHome> = shown
            .into_iter()
            .filter(|s| match s {
                // They say when nothing is coming up.
                CalendarHome::Today | CalendarHome::Week => true,
                CalendarHome::Later => (1 + WEEK..days).any(|d| !g.day(d).is_empty()),
                CalendarHome::Overdue => !overdue.is_empty(),
                CalendarHome::Plan => !plan.is_empty(),
                CalendarHome::Undated => !undated.is_empty(),
            })
            .collect();
        if sections.is_empty() && home::nothing::<CalendarHome>(ui, &st.settings, pal) {
            home::set_layout::<CalendarHome>(st, Default::default());
        }
        let mut open_day = None;
        home::columns(ui, &sections, None, true, |ui, section| match section {
            CalendarHome::Today => {
                if home::caption(ui, section.label(), Some("Open the Day view"), pal) {
                    open_day = Some(st.today);
                }
                let entries = g.day(0);
                rows(ui, st, entries, st.today, pal);
                if entries.is_empty() {
                    home::note(ui, "Nothing scheduled today", pal);
                }
            }
            CalendarHome::Week => days_ahead(ui, st, section, &g, 1..1 + WEEK, &mut open_day, pal),
            CalendarHome::Later => days_ahead(ui, st, section, &g, 1 + WEEK..days, &mut open_day, pal),
            CalendarHome::Overdue => tasks(ui, st, section, &overdue, Some(("Open Today in Tasks", Smart::Today)), pal),
            CalendarHome::Undated => tasks(ui, st, section, &undated, Some(("Open Someday in Tasks", Smart::Someday)), pal),
            CalendarHome::Plan => tasks(ui, st, section, &plan, None, pal),
        });
        if let Some(day) = open_day {
            cs.select(day, st.settings.week_starts_monday);
            cs.set_mode(CalMode::Day);
            cs.anchor = day;
            planner::set_home(st, false);
        }
    });
}

/// D, W, M and T open those days, as in the views. Returns whether Enter
/// asks for a new event.
fn keyboard(ctx: &egui::Context, st: &mut AppState, cs: &mut CalState) -> bool {
    if st.cal.busy() || st.dialog_open() || ctx.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ctx) {
        return false;
    }
    let (mode, enter) = ctx.input_mut(|i| {
        let mut key = |k: Key| i.consume_key(Modifiers::NONE, k);
        let modes = [(Key::D, CalMode::Day), (Key::W, CalMode::Week), (Key::M, CalMode::Month), (Key::T, cs.mode)];
        (modes.into_iter().find_map(|(k, mode)| key(k).then_some(mode)), key(Key::Enter))
    });
    if let Some(mode) = mode {
        cs.go_today(st.today);
        cs.set_mode(mode);
        planner::set_home(st, false);
    }
    enter
}

/// Tasks, each with whether it is done.
type Tasks = Vec<(Id, bool)>;

/// The open tasks that are overdue from an earlier day, and those without a
/// date, in the order to look at them. `lingering`: tasks completed a
/// moment ago, which keep their places.
fn to_place(st: &AppState, overdue: bool, undated: bool, lingering: &[Id]) -> (Tasks, Tasks) {
    if !super::planner_shows_tasks(st) || !(overdue || undated) {
        return Default::default();
    }
    let (mut late, mut free): (Vec<&Task>, Vec<&Task>) = (Vec::new(), Vec::new());
    for t in &st.store.tasks {
        if (t.is_done() && !lingering.contains(&t.id)) || t.is_deferred(st.today) {
            continue;
        }
        match t.due {
            Some(d) if overdue && d < st.today => late.push(t),
            None if undated => free.push(t),
            _ => {}
        }
    }
    late.sort_unstable_by_key(|t| (t.due, t.due_time, priority_rank(t.priority), t.order, t.id));
    free.sort_unstable_by_key(|t| (priority_rank(t.priority), !t.important, t.order, t.id));
    let ids = |tasks: Vec<&Task>| tasks.iter().map(|t| (t.id, t.is_done())).collect();
    (ids(late), ids(free))
}

/// Tasks beside the days; the caption and "Show all" open `list`, or the
/// Plan view without one.
fn tasks(ui: &mut egui::Ui, st: &mut AppState, section: CalendarHome, tasks: &[(Id, bool)], list: Option<(&str, Smart)>, pal: &Palette) {
    let mut all = home::caption(ui, section.label(), Some(list.map_or("Open the Plan view", |(tip, _)| tip)), pal);
    let shown = home::shown_of(tasks.len(), FEW, false);
    let due = if section == CalendarHome::Plan { Due::TimeOnly } else { Due::Shown };
    for &(id, done) in &tasks[..shown] {
        home::task_row(ui, st, id, TaskLook { done, due, planned: section == CalendarHome::Plan, ..Default::default() }, pal);
    }
    if shown < tasks.len() {
        all |= home::more_button(ui, format!("Show all {}", tasks.len()), pal);
    }
    match list {
        _ if !all => {}
        Some((_, smart)) => {
            st.section = Section::Tasks;
            st.selected_task = None;
            st.selection = Selection::Smart(smart);
            st.filter.clear();
        }
        None => crate::views::home::open_plan(ui.ctx(), st),
    }
}

/// The days with something on them, each under its name.
fn days_ahead(
    ui: &mut egui::Ui,
    st: &mut AppState,
    section: CalendarHome,
    g: &Gathered,
    days: std::ops::Range<usize>,
    open_day: &mut Option<NaiveDate>,
    pal: &Palette,
) {
    home::caption(ui, section.label(), None, pal);
    let mut first = true;
    for d in days {
        let entries = g.day(d);
        if entries.is_empty() {
            continue;
        }
        if !std::mem::take(&mut first) {
            ui.add_space(8.0);
        }
        let day = add_days(st.today, d as i64);
        let shown = home::shown_of(entries.len(), FEW, false);
        ui.push_id(day, |ui| {
            let name = if d == 1 { format!("Tomorrow, {}", day.format("%a %b %-d")) } else { day.format("%A, %b %-d").to_string() };
            let title = RichText::new(name).size(13.0).color(ui.visuals().strong_text_color());
            let r = ui.add(egui::Button::new(title).frame(false)).on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Open this day");
            rows(ui, st, &entries[..shown], day, pal);
            let more = shown < entries.len() && home::more_button(ui, format!("Show all {}", entries.len()), pal);
            if r.clicked() || more {
                *open_day = Some(day);
            }
        });
    }
    if first {
        home::note(ui, "Nothing scheduled in the next 7 days", pal);
    }
}

/// The events and tasks of `day`.
fn rows(ui: &mut egui::Ui, st: &mut AppState, entries: &[Entry], day: NaiveDate, pal: &Palette) {
    for e in entries {
        let Some(at) = e.event else {
            let look = TaskLook { done: e.done, due: Due::Hidden, ghost: e.ghost, indent: TIME_W, ..Default::default() };
            let rect = home::task_row(ui, st, e.id, look, pal);
            if let Some(time) = e.time {
                let late = !e.done && !e.ghost && day.and_time(time) < st.now;
                paint_time(ui, rect, &widgets::friendly_time(time), if late { pal.danger } else { pal.muted });
            }
            continue;
        };
        if let Some(event) = event(st, e.idx, e.id, at, e.time) {
            event_row(ui, st, &event, true, pal);
        }
    }
}

fn paint_time(ui: &egui::Ui, rect: Rect, text: &str, color: egui::Color32) {
    home::paint_line(ui, rect, rect.left(), rect.left() + TIME_W - 4.0, text, TextFormat::simple(FontId::proportional(12.5), color));
}

/// One occurrence of an event, as a row shows it.
pub struct EventItem {
    id: Id,
    at: NaiveDateTime,
    end: NaiveDateTime,
    title: String,
    place: String,
    /// When it starts on the row's day; `None`: before it, or it lasts all day.
    time: Option<NaiveTime>,
    all_day: bool,
    color: egui::Color32,
}

fn event(st: &AppState, idx: usize, id: Id, at: NaiveDateTime, time: Option<NaiveTime>) -> Option<EventItem> {
    let e = super::event_at(st, idx, id)?;
    Some(EventItem {
        id,
        at,
        end: at + e.duration(),
        title: e.title.clone(),
        place: e.location.clone(),
        time,
        all_day: e.all_day,
        color: super::calendar_color(st, e.calendar),
    })
}

/// Today's events in the calendars that are shown, for the Tasks home page.
pub fn today_events(st: &AppState) -> Vec<EventItem> {
    let mut events: Vec<EventItem> = super::visible_occurrences(st, st.today, 1)
        .into_iter()
        .filter_map(|o| event(st, o.idx, o.id, o.start, (!o.all_day && o.start.date() == st.today).then(|| o.start.time())))
        .collect();
    events.sort_by_key(|e| (e.time, e.at, e.id));
    events
}

/// Those events beside the tasks. Opening one shows it in the calendar.
pub fn event_rows(ui: &mut egui::Ui, st: &mut AppState, events: &[EventItem], pal: &Palette) {
    let shown = home::shown_of(events.len(), FEW, false);
    for e in &events[..shown] {
        if event_row(ui, st, e, false, pal) {
            st.section = Section::Calendar;
            st.cal.jump_to = Some(st.today);
        }
    }
    if shown < events.len() && home::more_button(ui, format!("Show all {}", events.len()), pal) {
        st.section = Section::Calendar;
        st.cal.jump_to = Some(st.today);
    }
}

/// An event: its time, colour and name, and how soon it is or where. A
/// click selects it; returns whether it (or a copy) was opened, by a click
/// or from its menu. `agenda`: on a row
/// among tasks, whose marks are as wide as its own.
fn event_row(ui: &mut egui::Ui, st: &mut AppState, e: &EventItem, agenda: bool, pal: &Palette) -> bool {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), home::ROW_H));
    let resp = ui.interact(rect, ui.id().with(("event", e.id, e.at)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &e.title));
    if ui.is_rect_visible(rect) {
        let selected = st.selected_event.is_some_and(|s| s.id == e.id && s.at.is_none_or(|at| at == e.at));
        home::paint_row_bg(ui, rect, selected, resp.hovered() || resp.has_focus());
        let past = e.end <= st.now;
        let time = match e.time {
            Some(time) => widgets::friendly_time(time),
            None if e.all_day => "All day".into(),
            // It began on an earlier day.
            None => "\u{2026}".into(),
        };
        paint_time(ui, rect, &time, pal.muted);
        let mark = pos2(rect.left() + if agenda { TIME_W + 8.0 } else { SIDE_TIME_W }, rect.center().y);
        let color = if past { e.color.gamma_multiply(0.5) } else { e.color };
        ui.painter().rect_filled(Rect::from_center_size(mark, vec2(4.0, 18.0)), 2, color);
        let x = mark.x + if agenda { 17.0 } else { 10.0 };
        let mut meta = Vec::new();
        if let Some(soon) = home::soon(e.at, e.end, st.now).filter(|_| !e.all_day) {
            meta.push((soon, pal.accent, None));
        }
        // Where only while the name still has room.
        if !e.place.is_empty() && rect.width() >= 300.0 {
            meta.push((e.place.clone(), pal.muted, None));
        }
        let right = home::paint_meta(ui, rect, x, 90.0, meta);
        let color = if past { pal.muted } else { ui.visuals().text_color() };
        home::paint_line(ui, rect, x, right, &e.title, TextFormat::simple(FontId::proportional(14.0), color));
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_ui(|ui| planner::event_tooltip(ui, st, e.id, e.at));
    let clicked = resp.clicked();
    if clicked {
        st.select_event(e.id, Some(e.at));
    }
    let mut opened = clicked;
    resp.context_menu(|ui| opened |= planner::event_menu(ui, st, e.id, e.at));
    opened
}

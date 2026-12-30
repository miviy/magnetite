//! The Calendar section: classes, appointments and task due dates together.
//!
//! * The sidebar has a mini month for jumping around, the list of calendars
//!   (show or hide each one, plus task due dates) and the import, export and
//!   subscribe actions.
//! * The centre shows a Day or Week time grid (`timegrid`) or the Month grid
//!   shared with the Tasks section, with the selected day's agenda.
//! * Background work (subscribed calendars, the file picker) and event
//!   alerts are driven from [`tick`], which the app calls with its other
//!   timers; it reports when it next needs to run instead of polling.
//!
//! View state (period, selected day, mode) lives in egui temp memory like the
//! Tasks calendar's. Settings remembers the layout and optionally the selected day.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::time::{Duration as StdDuration, Instant};

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};
use eframe::egui::{self, Align, Align2, Color32, FontId, Id as EId, Key, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind};

use super::editor::{self, NewAt};
use super::{add_days, first_of_month, gather, in_range, iso_week, month_title, week_start, weekday_names, Acts, CalMode, CalState, Scope};
use crate::events::{self, Calendar, Event, Feed, Scope as Which};
use crate::feeds;
use crate::icons::{self, Icon};
use crate::ics;
use crate::model::{CalendarView, Id};
use crate::state::AppState;
use crate::textbox::TextBox;
use crate::theme::{self, Palette};
use crate::widgets;

const STATE_ID: &str = "magnetite.planner";
/// After a failed refresh, wait this long before trying a subscription again.
const RETRY_AFTER: StdDuration = StdDuration::from_secs(5 * 60);
/// Most event alerts kept on screen.
const MAX_EVENT_ALERTS: usize = 20;
/// Alerts for an occurrence that started longer ago than this are dropped.
const ALERT_GRACE_HOURS: i64 = 12;
/// Refresh choices for subscriptions, in minutes (0 = only on request).
const REFRESH_CHOICES: [u32; 6] = [15, 30, 60, 360, 1440, 0];

// ===========================================================================
// State
// ===========================================================================

/// Dialogs and background work of the Calendar section, kept on `AppState`.
#[derive(Default)]
pub struct CalendarUi {
    /// The quick "new event" popup.
    pub new_event: Option<NewAt>,
    /// Open the new-event popup on the next frame (keyboard, palette).
    pub request_new_event: bool,
    /// Show the file picker on the next frame (palette).
    pub request_import: bool,
    /// Show this day on the next frame (palette).
    pub jump_to: Option<NaiveDate>,
    /// Last day shown, for “Where I left off”.
    pub selected_day: Option<NaiveDate>,
    pub import: Option<Import>,
    pub subscribe: Option<Subscribe>,
    pub export: Option<Export>,
    pub calendar_form: Option<CalendarForm>,
    pub scope_prompt: Option<ScopePrompt>,
    /// A calendar waiting for the delete confirmation.
    pub delete_calendar: Option<Id>,
    fetches: Vec<Fetch>,
    pick: Option<Receiver<feeds::Picked>>,
    /// Last automatic attempt per subscription, for backing off after errors.
    tried: HashMap<Id, Instant>,
    /// When event alerts were last looked at in this run.
    alerts_checked: Option<NaiveDateTime>,
}

impl CalendarUi {
    /// Whether the file chooser for a calendar file is open: its file comes
    /// back to this window only.
    pub fn choosing_file(&self) -> bool {
        self.pick.is_some()
    }

    /// A dialog or popup owns the keyboard.
    pub fn busy(&self) -> bool {
        self.new_event.is_some()
            || self.import.is_some()
            || self.subscribe.is_some()
            || self.export.is_some()
            || self.calendar_form.is_some()
            || self.scope_prompt.is_some()
            || self.delete_calendar.is_some()
    }

    fn refreshing(&self, id: Id) -> bool {
        self.fetches.iter().any(|f| f.target == FetchTarget::Calendar(id))
    }
}

/// A file that was read and waits for the user to pick where it goes.
pub struct Import {
    file: String,
    data: ics::Imported,
    /// `None` = a new calendar named `new_name`.
    into: Option<Id>,
    new_name: String,
}

/// The "subscribe by link" form.
#[derive(Default)]
pub struct Subscribe {
    url: String,
    reveal_url: bool,
    name: String,
    refresh_min: u32,
    error: Option<String>,
    /// Checking the link.
    busy: bool,
}

/// The export form: which calendars, and whether to add task due dates.
pub struct Export {
    calendars: Vec<(Id, bool)>,
    tasks: bool,
}

/// New calendar or rename/recolour an existing one.
pub struct CalendarForm {
    id: Option<Id>,
    name: String,
    color: [u8; 3],
}

/// An edit of a repeating event waiting for "this one or all of them".
#[derive(Clone, Copy, Debug)]
pub struct ScopePrompt {
    id: Id,
    at: NaiveDateTime,
    change: Change,
}

/// An edit made by dragging or from a menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// Start at this moment (same length).
    Move(NaiveDateTime),
    /// End at this moment.
    Resize(NaiveDateTime),
    /// Start here, all day (`true`) or timed with the default length.
    Retime(NaiveDateTime, bool),
    Delete,
}

#[derive(Clone, Debug, PartialEq)]
enum FetchTarget {
    Calendar(Id),
    /// The subscribe form is checking a new link.
    New { url: String, name: String, refresh_min: u32 },
}

struct Fetch {
    target: FetchTarget,
    rx: Receiver<feeds::Fetched>,
}

fn load_state(ctx: &egui::Context, st: &AppState) -> CalState {
    let mut cs = ctx.data(|d| d.get_temp::<CalState>(crate::split::id(STATE_ID))).unwrap_or_else(|| {
        let mut cs = CalState::new(st.today);
        if let Some(day) = st.cal.selected_day { cs.go_today(day); }
        cs
    });
    // Also when it was changed in Settings since the last frame.
    let mode = match st.settings.calendar_view {
        CalendarView::Day => CalMode::Day,
        CalendarView::Week => CalMode::Week,
        CalendarView::Month => CalMode::Month,
    };
    if cs.mode != mode {
        cs.set_mode(mode);
    }
    cs.planner = true;
    cs.work_week = !st.settings.calendar_weekends;
    cs.follow_today(st.today, st.settings.week_starts_monday);
    // A Monday-to-Friday week has no weekend: a Saturday or Sunday (picked in
    // the mini month, or today) shows the coming week from its Monday.
    if cs.work_week && cs.mode == CalMode::Week && super::is_weekend(cs.selected) {
        let monday = week_start(cs.selected, true) + Duration::days(7);
        cs.selected = monday;
        cs.anchor = monday;
    }
    cs
}

fn store_state(ctx: &egui::Context, st: &mut AppState, cs: CalState) {
    let view = match cs.mode {
        CalMode::Day => CalendarView::Day,
        CalMode::Week => CalendarView::Week,
        CalMode::Month => CalendarView::Month,
    };
    if view != st.settings.calendar_view {
        st.settings.calendar_view = view;
        st.settings_dirty = true;
    }
    st.cal.selected_day = Some(cs.selected);
    ctx.data_mut(|d| d.insert_temp(crate::split::id(STATE_ID), cs));
}

// ===========================================================================
// Centre
// ===========================================================================

/// Show the home page, or go back to the days.
pub fn set_home(st: &mut AppState, on: bool) {
    if on {
        // On a narrow window their details would cover it.
        st.selected_task = None;
        st.selected_event = None;
    }
    if st.settings.calendar_at_home != on {
        st.settings.calendar_at_home = on;
        st.settings_dirty = true;
    }
}

pub fn central(ui: &mut egui::Ui, st: &mut AppState) {
    let ctx = ui.ctx().clone();
    let monday = st.settings.week_starts_monday;
    let mut cs = load_state(&ctx, st);
    let pal = theme::palette(ui, &st.settings);
    let mut acts = Acts::default();

    if let Some(day) = st.cal.jump_to.take() {
        cs.select(day, monday);
        cs.anchor = day;
        set_home(st, false);
    }
    if std::mem::take(&mut st.cal.request_import) {
        start_import(&ctx, st);
    }
    if st.settings.calendar_at_home {
        super::home::show(ui, st, &mut cs, &pal);
        editor::new_event_popup(&ctx, st, &pal);
        store_state(&ctx, st, cs);
        return;
    }
    let enter = super::keyboard(&ctx, st, &mut cs, monday);
    if enter || std::mem::take(&mut st.cal.request_new_event) {
        let pos = ui.max_rect().center_top() + egui::vec2(-130.0, 90.0);
        st.cal.new_event = Some(default_new(st, cs.selected, pos));
    }
    header(ui, st, &mut cs, monday, &pal);
    ui.add_space(4.0);
    let (start, days) = cs.range(monday);
    if st.events.show_tasks && st.settings.tasks_section {
        let unscheduled = st.store.tasks.iter().filter(|t| t.due.is_none() && !t.is_done()).count();
        super::unscheduled_tray(ui, st, unscheduled, Scope::Planner, &pal, &mut acts);
        ui.add_space(4.0);
    }

    let avail = ui.available_rect_before_wrap();
    match cs.mode {
        CalMode::Day | CalMode::Week => super::timegrid::show(ui, st, &cs, avail, start, days, &pal, &mut acts),
        CalMode::Month => {
            let g = gather(st, start, days, Scope::Planner);
            super::layout::month_area(ui, avail, "calendar_month", |ui, r| {
                super::month_grid(ui, st, &mut cs, r, start, &g, &pal, &mut acts);
            });
        }
    }
    ui.advance_cursor_after_rect(avail);
    super::apply(st, &mut cs, acts, monday);
    editor::new_event_popup(&ctx, st, &pal);
    store_state(&ctx, st, cs);
}

/// A new event on `day` at the next free hour (today) or the day's start hour.
pub(crate) fn default_new(st: &AppState, day: NaiveDate, pos: Pos2) -> NewAt {
    let start = if day == st.today {
        events::next_hour(st.now)
    } else {
        let hour = (u32::from(st.settings.calendar_day_start) + 1).min(23);
        day.and_time(NaiveTime::from_hms_opt(hour, 0, 0).unwrap_or(NaiveTime::MIN))
    };
    NewAt::timed(start, start + Duration::minutes(i64::from(st.settings.calendar_event_minutes)), pos)
}

/// Day, Week and Month (none of them `current` on the home page). Returns
/// the one that was picked.
pub(super) fn mode_switch(ui: &mut egui::Ui, current: Option<CalMode>) -> Option<CalMode> {
    let mut mode = current;
    let options = [
        (Some(CalMode::Day), "Day", "Day view (D)".to_owned()),
        (Some(CalMode::Week), "Week", "Week view (W)".to_owned()),
        (Some(CalMode::Month), "Month", "Month view (M)".to_owned()),
    ];
    widgets::segmented(ui, &mut mode, &options, false).then_some(mode).flatten()
}

fn header(ui: &mut egui::Ui, st: &mut AppState, cs: &mut CalState, monday: bool, pal: &Palette) {
    let compact = ui.available_width() < 700.0;
    ui.add_space(if compact { 4.0 } else { 12.0 });
    let today = st.today;
    let navigation = |ui: &mut egui::Ui, cs: &mut CalState| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let (prev, next) = match cs.mode {
            CalMode::Day => ("Previous day (PgUp)", "Next day (PgDn)"),
            CalMode::Week => ("Previous week (PgUp)", "Next week (PgDn)"),
            CalMode::Month => ("Previous month (PgUp)", "Next month (PgDn)"),
        };
        if icons::button(ui, Icon::Back, false, prev).clicked() {
            cs.go(-1, monday);
        }
        let tip = format!("Jump to today, {} (T)", today.format("%A, %B %-d"));
        if icons::text_button(ui, "Today", false, &tip).clicked() {
            cs.go_today(today);
        }
        if icons::button(ui, Icon::Forward, false, next).clicked() {
            cs.go(1, monday);
        }
        ui.add_space(8.0);
        let (start, days) = cs.range(monday);
        let title = match cs.mode {
            CalMode::Month => month_title(cs.anchor),
            CalMode::Week => super::week_title_n(start, days),
            CalMode::Day if compact => cs.anchor.format("%a, %b %-d, %Y").to_string(),
            CalMode::Day => cs.anchor.format("%A, %B %-d, %Y").to_string(),
        };
        ui.add(egui::Label::new(RichText::new(title).size(if compact { 16.0 } else { 20.0 })).truncate());
        if cs.mode == CalMode::Week && !compact {
            ui.add_space(6.0);
            ui.label(RichText::new(format!("Week {}", iso_week(week_start(start, true), true))).small().color(pal.muted));
        }
    };
    let actions = |ui: &mut egui::Ui, cs: &mut CalState, st: &mut AppState| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if let Some(mode) = mode_switch(ui, Some(cs.mode)) {
                cs.set_mode(mode);
            }
            if cs.mode == CalMode::Month && !compact {
                let r = icons::text_button(ui, "Agenda", cs.show_day_panel, "Show or hide the selected day's agenda");
                if r.clicked() {
                    cs.show_day_panel = !cs.show_day_panel;
                }
            }
            let add = ui.add(widgets::primary(ui, if compact { "New" } else { "New event" }));
            let add = add.on_hover_text(format!("Add an event on {} (Enter)", cs.selected.format("%a, %b %-d")));
            if add.clicked() {
                st.cal.new_event = Some(default_new(st, cs.selected, add.rect.left_bottom() + egui::vec2(-160.0, 6.0)));
            }
        });
    };
    if compact {
        ui.horizontal(|ui| navigation(ui, cs));
        ui.horizontal(|ui| actions(ui, cs, st));
    } else {
        ui.horizontal(|ui| {
            navigation(ui, cs);
            actions(ui, cs, st);
        });
    }
}

// ===========================================================================
// Sidebar
// ===========================================================================

pub fn sidebar(ui: &mut egui::Ui, st: &mut AppState) {
    let ctx = ui.ctx().clone();
    let mut cs = load_state(&ctx, st);
    let pal = theme::palette(ui, &st.settings);
    crate::reorder::scrolled(ui, "magnetite.planner.sidebar", |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let home = widgets::nav_row(ui, st.settings.calendar_at_home, widgets::NavMark::Icon(Icon::Home, None), "Home", None, 0.0, pal.accent);
        if home.on_hover_text(st.keymap.tip("The days ahead on one page", crate::shortcuts::Action::CalendarHome)).clicked() {
            set_home(st, true);
        }
        ui.add_space(8.0);
        mini_month(ui, st, &mut cs, &pal);
        ui.add_space(10.0);
        calendars(ui, st, &pal);
        ui.add_space(12.0);
    });
    store_state(&ctx, st, cs);
}

/// A small month for picking a day; the visible period is shaded.
fn mini_month(ui: &mut egui::Ui, st: &mut AppState, cs: &mut CalState, pal: &Palette) {
    let monday = st.settings.week_starts_monday;
    let shown = cs.mini.unwrap_or_else(|| first_of_month(cs.anchor));
    let title = if ui.available_width() < 196.0 { shown.format("%b %Y").to_string() } else { month_title(shown) };
    ui.horizontal(|ui| {
        ui.add_space(widgets::NAV_ICON_X);
        ui.label(RichText::new(title).font(theme::bold(13.5)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if icons::button(ui, Icon::Forward, false, "Next month").clicked() {
                cs.mini = Some(crate::model::add_months(shown, 1));
            }
            if icons::button(ui, Icon::Back, false, "Previous month").clicked() {
                cs.mini = Some(crate::model::add_months(shown, -1));
            }
        });
    });
    ui.add_space(4.0);
    let width = ui.available_width();
    let cell = ((width - 16.0) / 7.0).clamp(18.0, 30.0);
    let grid_w = cell * 7.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, cell * 7.0), Sense::hover());
    let left = rect.left() + (width - grid_w) / 2.0;
    let painter = ui.painter().clone();
    for (i, name) in weekday_names(monday).iter().enumerate() {
        let c = egui::pos2(left + (i as f32 + 0.5) * cell, rect.top() + cell * 0.5);
        painter.text(c, Align2::CENTER_CENTER, &name[..1], FontId::proportional(10.5), pal.muted);
    }
    let grid_start = week_start(shown, monday);
    let (vis_start, vis_days) = cs.range(monday);
    let text = ui.visuals().text_color();
    // The home page shows no period of the calendar's.
    let at_home = st.settings.calendar_at_home;
    for i in 0..42 {
        let d = add_days(grid_start, i as i64);
        let (row, col) = (i / 7, i % 7);
        let r = Rect::from_min_size(egui::pos2(left + col as f32 * cell, rect.top() + (row + 1) as f32 * cell), egui::vec2(cell, cell));
        let resp = ui.interact(r, crate::split::id(("magnetite.mini", i)), Sense::click());
        if !at_home && cs.mode == CalMode::Week && in_range(d, vis_start, vis_days) && (d == vis_start || col == 0) {
            // A single band for the visible week, split at a row boundary.
            let remaining = vis_days - (d - vis_start).num_days() as usize;
            let width = cell * remaining.min(7 - col) as f32;
            let span = Rect::from_min_size(r.min, egui::vec2(width, cell));
            painter.rect_filled(span.shrink(1.0), theme::radius(), pal.accent.gamma_multiply(0.12));
        }
        let c = r.center();
        let radius = cell * 0.42;
        let is_today = d == st.today;
        if is_today {
            painter.circle_filled(c, radius, pal.accent);
        } else if resp.hovered() {
            painter.circle_filled(c, radius, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        if d == cs.selected && !is_today && !at_home {
            painter.circle_stroke(c, radius, Stroke::new(1.3, pal.accent));
        }
        let color = if is_today {
            widgets::contrast_text(pal.accent)
        } else if d.month() == shown.month() {
            text
        } else {
            pal.muted.gamma_multiply(0.6)
        };
        painter.text(c, Align2::CENTER_CENTER, d.day().to_string(), FontId::proportional(11.5), color);
        if resp.on_hover_text(d.format("%A, %B %-d").to_string()).clicked() {
            cs.select(d, monday);
            cs.anchor = d;
            cs.mini = None;
            st.selected_event = None;
            set_home(st, false);
        }
    }
}

/// The calendars list: visibility, colours and the add / import / export menu.
fn calendars(ui: &mut egui::Ui, st: &mut AppState, pal: &Palette) {
    ui.horizontal(|ui| {
        ui.add_space(widgets::NAV_ICON_X);
        ui.label(RichText::new("Calendars").small().strong().color(pal.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let plus = icons::button(ui, Icon::Plus, false, "Add, import or export calendars");
            egui::Popup::menu(&plus).show(|ui| add_menu(ui, st));
        });
    });
    let local: Vec<Id> = st.events.calendars_sorted().iter().filter(|c| !c.read_only()).map(|c| c.id).collect();
    for id in local {
        calendar_row(ui, st, id, pal);
    }
    if st.settings.tasks_section {
        let r = toggle_row(ui, st.events.show_tasks, pal.accent, true, "Task due dates", None);
        if r.clicked() {
            st.events.show_tasks = !st.events.show_tasks;
            st.events.dirty = true;
        }
        r.on_hover_text("Show tasks with a due date next to your events");
    }
    let subscribed: Vec<Id> = st.events.calendars_sorted().iter().filter(|c| c.read_only()).map(|c| c.id).collect();
    if !subscribed.is_empty() {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(widgets::NAV_ICON_X);
            ui.label(RichText::new("Subscribed").small().strong().color(pal.muted));
        });
        for id in subscribed {
            calendar_row(ui, st, id, pal);
        }
    }
    ui.add_space(8.0);
    for (icon, label, tip, action) in [
        (Icon::Link, "Subscribe by link\u{2026}", "Show a Google, Outlook, iCloud or school calendar here and keep it up to date", 0),
        (Icon::ArrowDown, "Import .ics file\u{2026}", "Add the events of a calendar file", 1),
        (Icon::ArrowUp, "Export\u{2026}", "Save your calendars as an .ics file for another calendar app", 2),
    ] {
        let r = widgets::nav_row(ui, false, widgets::NavMark::Icon(icon, None), label, None, 0.0, pal.accent).on_hover_text(tip);
        if r.clicked() {
            match action {
                0 => open_subscribe(st),
                1 => start_import(ui.ctx(), st),
                _ => open_export(st),
            }
        }
    }
    ui.add_space(8.0);
    crate::trash::dialog::sidebar_row(ui, st, pal);
}

fn add_menu(ui: &mut egui::Ui, st: &mut AppState) {
    ui.set_min_width(200.0);
    if ui.button("New calendar\u{2026}").clicked() {
        let n = st.events.calendars.len();
        st.cal.calendar_form = Some(CalendarForm { id: None, name: String::new(), color: events::CALENDAR_COLORS[n % events::CALENDAR_COLORS.len()] });
        ui.close();
    }
    if ui.button("Subscribe by link\u{2026}").clicked() {
        open_subscribe(st);
        ui.close();
    }
    if ui.button("Import .ics file\u{2026}").clicked() {
        start_import(ui.ctx(), st);
        ui.close();
    }
    if ui.button("Export\u{2026}").clicked() {
        open_export(st);
        ui.close();
    }
}

/// A sidebar row with a colour checkbox: filled when shown, outlined when hidden.
fn toggle_row(ui: &mut egui::Ui, on: bool, color: Color32, ring: bool, label: &str, status: Option<(&str, Color32)>) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), widgets::NAV_ROW_H), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), on, label));
    if ui.is_rect_visible(rect) {
        widgets::paint_item_bg(ui, rect, false, resp.hovered());
        let c = egui::pos2(rect.left() + widgets::NAV_ICON_X + 7.0, rect.center().y);
        let p = ui.painter();
        if ring {
            // Task due dates look like tasks: a ring.
            if on {
                p.circle_filled(c, 6.0, color);
                super::tick(p, c, 6.0, super::text_on(color));
            } else {
                p.circle_stroke(c, 6.0, Stroke::new(1.4, color));
            }
        } else {
            let b = Rect::from_center_size(c, egui::vec2(13.0, 13.0));
            if on {
                p.rect_filled(b, 3, color);
                super::tick(p, c, 6.0, super::text_on(color));
            } else {
                p.rect_stroke(b, 3, Stroke::new(1.4, color), StrokeKind::Inside);
            }
        }
        let right = status.map_or(0.0, |(t, _)| 10.0 + t.chars().count() as f32 * 6.5);
        let max_w = (rect.right() - 8.0 - right - (rect.left() + widgets::NAV_LABEL_X)).max(10.0);
        let color_text = if on { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
        let mut job = egui::text::LayoutJob::single_section(label.to_owned(), egui::TextFormat::simple(FontId::proportional(14.0), color_text));
        job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
        let galley = p.layout_job(job);
        p.galley(egui::pos2(rect.left() + widgets::NAV_LABEL_X, rect.center().y - galley.size().y / 2.0), galley, color_text);
        if let Some((text, c)) = status {
            p.text(egui::pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, text, FontId::proportional(11.5), c);
        }
    }
    resp
}

fn calendar_row(ui: &mut egui::Ui, st: &mut AppState, id: Id, pal: &Palette) {
    let Some(cal) = st.events.calendar(id).cloned() else { return };
    let color = theme::rgb(cal.color);
    let status = cal.feed.as_ref().map(|f| {
        if st.cal.refreshing(id) {
            ("Updating\u{2026}", pal.muted)
        } else if f.error.is_some() {
            ("Failed", pal.danger)
        } else {
            ("", pal.muted)
        }
    });
    let r = toggle_row(ui, cal.visible, color, false, &cal.name, status.filter(|(t, _)| !t.is_empty()));
    // Drag to put it before or after another calendar of its kind.
    let r = crate::reorder::source(r, || crate::reorder::SidebarDrag::Calendar(id));
    crate::reorder::drop_on_calendar(ui, st, id, r.rect);
    if r.clicked() {
        if let Some(c) = st.events.calendar_mut(id) {
            c.visible = !c.visible;
        }
    }
    let r = r.on_hover_ui(|ui| {
        ui.label(RichText::new(&cal.name).strong());
        let n = st.events.events.iter().filter(|e| e.calendar == id).count();
        ui.label(format!("{n} event{}", if n == 1 { "" } else { "s" }));
        if let Some(f) = &cal.feed {
            ui.label(RichText::new(format!("From {}", feeds::display_url(&f.url))).color(pal.muted));
            match (&f.error, f.fetched) {
                (Some(e), _) => {
                    ui.label(RichText::new(e).color(pal.danger));
                }
                (None, Some(t)) => {
                    ui.label(RichText::new(format!("Updated {}", relative(t, st.now))).color(pal.muted));
                }
                _ => {}
            }
            ui.label(RichText::new("Read-only: change it where it comes from.").small().color(pal.muted));
        }
        ui.label(RichText::new(if cal.visible { "Click to hide" } else { "Click to show" }).small().color(pal.muted));
    });
    r.context_menu(|ui| calendar_menu(ui, st, &cal));
}

fn calendar_menu(ui: &mut egui::Ui, st: &mut AppState, cal: &Calendar) {
    ui.set_min_width(180.0);
    let id = cal.id;
    if ui.button("Show only this calendar").clicked() {
        for c in &mut st.events.calendars {
            c.visible = c.id == id;
        }
        st.events.dirty = true;
        ui.close();
    }
    if !cal.read_only() && ui.button("New events go here").clicked() {
        st.events.default_calendar = id;
        st.events.dirty = true;
        ui.close();
    }
    if let Some(feed) = &cal.feed {
        if ui.add_enabled(!st.cal.refreshing(id), egui::Button::new("Refresh now")).clicked() {
            refresh(ui.ctx(), st, id);
            ui.close();
        }
        ui.menu_button("Refresh automatically", |ui| {
            for m in REFRESH_CHOICES {
                if ui.selectable_label(feed.refresh_min == m, refresh_label(m)).clicked() {
                    if let Some(f) = st.events.calendar_mut(id).and_then(|c| c.feed.as_mut()) {
                        f.refresh_min = m;
                    }
                    ui.close();
                }
            }
        });
        if ui.button("Copy link").on_hover_text("Copy the calendar's private address").clicked() {
            ui.ctx().copy_text(feed.url.clone());
            st.toast("Link copied. Anyone with it can see this calendar.");
            ui.close();
        }
    }
    ui.separator();
    let kind: Vec<Id> = st.events.calendars_sorted().iter().filter(|c| c.read_only() == cal.read_only()).map(|c| c.id).collect();
    if ui.add_enabled(kind.first() != Some(&id), egui::Button::new("Move up")).clicked() {
        st.events.move_calendar(id, -1);
        ui.close();
    }
    if ui.add_enabled(kind.last() != Some(&id), egui::Button::new("Move down")).clicked() {
        st.events.move_calendar(id, 1);
        ui.close();
    }
    if ui.button("Rename or recolour\u{2026}").clicked() {
        st.cal.calendar_form = Some(CalendarForm { id: Some(id), name: cal.name.clone(), color: cal.color });
        ui.close();
    }
    if ui.button("Export\u{2026}").clicked() {
        open_export(st);
        if let Some(x) = st.cal.export.as_mut() {
            for (c, on) in &mut x.calendars {
                *on = *c == id;
            }
            x.tasks = false;
        }
        ui.close();
    }
    ui.separator();
    if ui.button("Archive calendar…").clicked() {
        crate::archive::ask(st, vec![crate::archive::Key::Active(crate::archive::Kind::Calendars, id)],
            format!("Archive “{}” with all its events? Subscriptions pause until restored.", cal.name));
        ui.close();
    }
    let last_local = !cal.read_only() && st.events.calendars.iter().filter(|c| !c.read_only()).count() <= 1;
    let label = if cal.read_only() { "Unsubscribe\u{2026}" } else { "Delete calendar\u{2026}" };
    if ui.add_enabled(!last_local, egui::Button::new(label)).on_disabled_hover_text("Keep at least one calendar of your own").clicked() {
        st.cal.delete_calendar = Some(id);
        ui.close();
    }
}

fn refresh_label(m: u32) -> String {
    match m {
        0 => "Only when I ask".into(),
        m if m % 1440 == 0 => if m == 1440 { "Every day".into() } else { format!("Every {} days", m / 1440) },
        m if m % 60 == 0 => if m == 60 { "Every hour".into() } else { format!("Every {} hours", m / 60) },
        m => format!("Every {m} minutes"),
    }
}

/// "just now", "5 min ago", "3 h ago", "Nov 28".
fn relative(t: NaiveDateTime, now: NaiveDateTime) -> String {
    let m = (now - t).num_minutes();
    match m {
        ..=0 => "just now".into(),
        1..=59 => format!("{m} min ago"),
        60..=1439 => format!("{} h ago", m / 60),
        _ => t.format("%b %-d").to_string(),
    }
}

// ===========================================================================
// Event menu, tooltip and changes
// ===========================================================================

pub fn event_tooltip(ui: &mut egui::Ui, st: &AppState, id: Id, at: NaiveDateTime) {
    let Some(e) = st.events.event(id) else { return };
    let pal = theme::palette(ui, &st.settings);
    ui.set_max_width(300.0);
    ui.label(RichText::new(&e.title).strong());
    let day = widgets::friendly_date(at.date(), st.today);
    ui.label(format!("{day}, {}", events::time_range(at, at + e.duration(), e.all_day)));
    if !e.location.is_empty() {
        ui.label(RichText::new(&e.location).color(pal.muted));
    }
    if let Some(cal) = st.events.calendar(e.calendar) {
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.0, theme::rgb(cal.color));
            ui.label(RichText::new(&cal.name).small().color(pal.muted));
        });
    }
    if let Some(r) = e.repeat {
        let until = e.repeat_until.map(|u| format!(" until {}", u.format("%b %-d, %Y"))).unwrap_or_default();
        ui.label(RichText::new(format!("{}{until}", r.describe())).small().color(pal.muted));
    }
    let hint = if st.events.is_read_only(e.calendar) { "From a subscribed calendar (read-only)" } else { "Drag to move \u{b7} click to edit" };
    ui.label(RichText::new(hint).small().color(pal.muted));
}

/// Right-click menu of an event occurrence. Returns whether it opened the
/// event or a copy of it.
pub fn event_menu(ui: &mut egui::Ui, st: &mut AppState, id: Id, at: NaiveDateTime) -> bool {
    let Some(e) = st.events.event(id).cloned() else {
        ui.close();
        return false;
    };
    let mut opened = false;
    crate::widgets::menu(ui);
    let read_only = st.events.is_read_only(e.calendar);
    if ui.button(if read_only { "Show details" } else { "Edit" }).clicked() {
        st.select_event(id, Some(at));
        opened = true;
        ui.close();
    }
    if let Some(url) = ics::safe_link(&e.url) {
        if ui.button("Open link").on_hover_text(&url).clicked() {
            if let Err(err) = feeds::open_link(&url) {
                st.toast_err(err);
            }
            ui.close();
        }
    }
    let label = if read_only { "Copy to my calendar" } else { "Duplicate" };
    if ui.button(label).on_hover_text("A separate copy of this occurrence you can edit").clicked() {
        let mut copy = e.clone();
        copy.start = at;
        copy.end = at + e.duration();
        copy.repeat = None;
        copy.repeat_until = None;
        copy.skip.clear();
        copy.uid = String::new();
        copy.alerted = Some(st.now);
        if read_only {
            copy.calendar = st.events.writable_default();
        }
        let new = st.events.insert(copy);
        st.select_event(new, Some(at));
        opened = true;
        ui.close();
    }
    if !read_only {
        let others: Vec<(Id, String)> =
            st.events.calendars_sorted().iter().filter(|c| !c.read_only() && c.id != e.calendar).map(|c| (c.id, c.name.clone())).collect();
        if !others.is_empty() {
            ui.menu_button("Move to calendar", |ui| {
                for (cid, name) in others {
                    if ui.button(name).clicked() {
                        if let Some(ev) = st.events.event_mut(id) {
                            ev.calendar = cid;
                        }
                        ui.close();
                    }
                }
            });
        }
        ui.separator();
        if ui.button(if e.repeat.is_some() { "Archive series" } else { "Archive" }).clicked() {
            crate::archive::quick(st, &[crate::archive::Key::Active(crate::archive::Kind::Events, id)]);
            ui.close();
        }
        if ui.button(RichText::new("Delete").color(theme::current(ui).danger)).clicked() {
            change_event(st, id, at, Change::Delete);
            ui.close();
        }
    }
    opened
}

/// Apply a change to an event occurrence. A repeating event first asks
/// whether it applies to this occurrence or the whole series.
pub fn change_event(st: &mut AppState, id: Id, at: NaiveDateTime, change: Change) {
    let Some(e) = st.events.event(id) else { return };
    if st.events.is_read_only(e.calendar) {
        st.toast("This event comes from a subscribed calendar. Change it where it comes from.");
        return;
    }
    if e.repeat.is_some() {
        st.cal.scope_prompt = Some(ScopePrompt { id, at, change });
        return;
    }
    apply_change(st, id, at, Which::All, change);
}

fn apply_change(st: &mut AppState, id: Id, at: NaiveDateTime, which: Which, change: Change) {
    let title = st.events.event(id).map(|e| widgets::ellipsize(&e.title, 40)).unwrap_or_default();
    let target = match change {
        Change::Move(to) => st.events.move_to(id, which, to),
        Change::Resize(end) => st.events.resize(id, which, end),
        Change::Retime(to, all_day) => {
            let len = Duration::minutes(i64::from(st.settings.calendar_event_minutes));
            let target = st.events.move_to(id, which, to);
            if let Some(e) = target.and_then(|t| st.events.event_mut(t)) {
                e.all_day = all_day;
                e.end = if all_day { e.start + Duration::days(1) } else { e.start + len };
            }
            target
        }
        Change::Delete => {
            match which {
                Which::One(at) if st.events.event(id).is_some_and(|e| e.repeat.is_some()) => {
                    st.events.delete_occurrence(id, at);
                    st.toast("Deleted this occurrence");
                }
                _ => st.delete_event_with_undo(id),
            }
            if st.selected_event.is_some_and(|r| r.id == id && (which == Which::All || r.at == Some(at))) {
                st.selected_event = None;
            }
            return;
        }
    };
    if target.is_none() && matches!(change, Change::Move(_) | Change::Retime(..)) && which == Which::All {
        st.toast(format!(
            "\u{201c}{title}\u{201d} repeats every few weeks, and that move would put some of its days in the wrong week. Move one occurrence, or change its days in the editor."
        ));
    }
    // Keep the editor on the event that now holds the moved occurrence.
    if let Some(new) = target {
        if st.selected_event.is_some_and(|r| r.id == id) {
            let at = st.events.event(new).map(|e| e.start).or(Some(at));
            st.selected_event = Some(crate::state::EventRef { id: new, at });
        }
    }
}

// ===========================================================================
// Dialogs
// ===========================================================================

/// Every Calendar dialog (called each frame, whatever section is showing).
pub fn dialogs(ctx: &egui::Context, st: &mut AppState) {
    scope_dialog(ctx, st);
    import_dialog(ctx, st);
    subscribe_dialog(ctx, st);
    export_dialog(ctx, st);
    calendar_dialog(ctx, st);
    delete_calendar_dialog(ctx, st);
}

fn buttons(ui: &mut egui::Ui, primary: &str, enabled: bool, danger: bool) -> (bool, bool) {
    let mut ok = false;
    let mut cancel = false;
    ui.horizontal(|ui| {
        let fill = if danger { crate::theme::current(ui).danger } else { ui.visuals().hyperlink_color };
        let text = RichText::new(primary).color(widgets::contrast_text(fill));
        if ui.add_enabled(enabled, egui::Button::new(text).fill(fill)).clicked() {
            ok = true;
        }
        if ui.button("Cancel").clicked() {
            cancel = true;
        }
    });
    (ok, cancel)
}

fn scope_dialog(ctx: &egui::Context, st: &mut AppState) {
    let Some(p) = st.cal.scope_prompt else { return };
    let Some(title) = st.events.event(p.id).map(|e| e.title.clone()) else {
        st.cal.scope_prompt = None;
        return;
    };
    let mut choice: Option<Option<Which>> = None;
    let modal = egui::Modal::new(EId::new("magnetite.scope")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(360.0);
        let deleting = p.change == Change::Delete;
        ui.heading(if deleting { "Delete a repeating event" } else { "Change a repeating event" });
        ui.add_space(6.0);
        let day = p.at.format("%A, %B %-d");
        ui.label(format!("\u{201c}{}\u{201d} repeats. Apply this to the occurrence on {day} only, or to every occurrence?", widgets::ellipsize(&title, 60)));
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let accent = ui.visuals().hyperlink_color;
            if ui.add(egui::Button::new(RichText::new("Only this event").color(widgets::contrast_text(accent))).fill(accent)).clicked() {
                choice = Some(Some(Which::One(p.at)));
            }
            if ui.button("All events").clicked() {
                choice = Some(Some(Which::All));
            }
            if ui.button("Cancel").clicked() {
                choice = Some(None);
            }
        });
        // Enter picks the first choice, unless a button has the keyboard (its own Enter wins).
        if choice.is_none() && ui.memory(|m| m.focused().is_none()) && ui.input(|i| i.key_pressed(Key::Enter)) {
            choice = Some(Some(Which::One(p.at)));
        }
    });
    if modal.should_close() && choice.is_none() {
        choice = Some(None);
    }
    if let Some(which) = choice {
        st.cal.scope_prompt = None;
        if let Some(which) = which {
            // Moving the whole series by dragging one occurrence moves every
            // occurrence by the same amount.
            let change = match (which, p.change) {
                (Which::All, Change::Move(to)) => match st.events.event(p.id) {
                    Some(e) => Change::Move(e.start + (to - p.at)),
                    None => return,
                },
                (Which::All, Change::Resize(end)) => match st.events.event(p.id) {
                    Some(e) => Change::Resize(e.start + (end - p.at)),
                    None => return,
                },
                (Which::All, Change::Retime(to, all_day)) => match st.events.event(p.id) {
                    Some(e) => Change::Retime(e.start + (to - p.at), all_day),
                    None => return,
                },
                (_, c) => c,
            };
            apply_change(st, p.id, p.at, which, change);
        }
    }
}

fn delete_calendar_dialog(ctx: &egui::Context, st: &mut AppState) {
    let Some(id) = st.cal.delete_calendar else { return };
    let Some(cal) = st.events.calendar(id).cloned() else {
        st.cal.delete_calendar = None;
        return;
    };
    let n = st.events.events.iter().filter(|e| e.calendar == id).count();
    let mut done = None;
    let modal = egui::Modal::new(EId::new("magnetite.delete_calendar")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(340.0);
        if cal.read_only() {
            ui.heading("Unsubscribe?");
            ui.add_space(6.0);
            ui.label(format!("\u{201c}{}\u{201d} will be removed from Magnetite. The original calendar isn't affected.", cal.name));
        } else {
            ui.heading("Delete calendar?");
            ui.add_space(6.0);
            ui.label(format!("\u{201c}{}\u{201d} and its {n} event{} will be moved to the trash. You can restore them.", cal.name, if n == 1 { "" } else { "s" }));
        }
        ui.add_space(12.0);
        let (ok, cancel) = buttons(ui, if cal.read_only() { "Unsubscribe" } else { "Move to trash" }, true, true);
        if ok {
            done = Some(true);
        } else if cancel {
            done = Some(false);
        }
    });
    if modal.should_close() && done.is_none() {
        done = Some(false);
    }
    if let Some(confirmed) = done {
        st.cal.delete_calendar = None;
        let before = crate::trash::marks(st);
        if confirmed && st.events.delete_calendar(id).is_some() {
            st.cal.fetches.retain(|f| f.target != FetchTarget::Calendar(id));
            st.validate_selection();
            let text = if cal.read_only() { format!("Removed \u{201c}{}\u{201d}", cal.name) } else { format!("Moved \u{201c}{}\u{201d} to the trash", cal.name) };
            st.deleted_toast(text, before);
        }
    }
}

fn calendar_dialog(ctx: &egui::Context, st: &mut AppState) {
    let Some(mut form) = st.cal.calendar_form.take() else { return };
    let mut done = None;
    let modal = egui::Modal::new(EId::new("magnetite.calendar_form")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(320.0);
        ui.heading(if form.id.is_some() { "Edit calendar" } else { "New calendar" });
        ui.add_space(6.0);
        let r = ui.add(TextBox::new(egui::TextEdit::singleline(&mut form.name).hint_text("Name, e.g. Fall semester").desired_width(f32::INFINITY)));
        if !r.has_focus() && !r.lost_focus() && form.name.is_empty() {
            r.request_focus();
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        ui.add_space(6.0);
        color_swatches(ui, &mut form.color);
        ui.add_space(10.0);
        let (ok, cancel) = buttons(ui, if form.id.is_some() { "Save" } else { "Create" }, !form.name.trim().is_empty(), false);
        if (ok || enter) && !form.name.trim().is_empty() {
            done = Some(true);
        } else if cancel {
            done = Some(false);
        }
    });
    if modal.should_close() && done.is_none() {
        done = Some(false);
    }
    match done {
        Some(true) => match form.id {
            Some(id) => {
                if let Some(c) = st.events.calendar_mut(id) {
                    c.name = crate::model::clean_name(&form.name, &c.name.clone());
                    c.color = form.color;
                }
            }
            None => {
                let id = st.events.add_calendar(&form.name, form.color);
                st.events.default_calendar = id;
                st.toast_ok(format!("Created \u{201c}{}\u{201d}. New events go here.", form.name.trim()));
            }
        },
        Some(false) => {}
        None => st.cal.calendar_form = Some(form),
    }
}

fn color_swatches(ui: &mut egui::Ui, color: &mut [u8; 3]) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for c in events::CALENDAR_COLORS {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), Sense::click());
            ui.painter().circle_filled(rect.center(), 8.0, theme::rgb(c));
            if *color == c {
                ui.painter().circle_stroke(rect.center(), 10.0, Stroke::new(1.5, ui.visuals().strong_text_color()));
            }
            if resp.clicked() {
                *color = c;
            }
        }
    });
}

// ----- import ----------------------------------------------------------------

/// Show the system file picker; the chosen file opens the import dialog.
pub fn start_import(ctx: &egui::Context, st: &mut AppState) {
    if st.cal.pick.is_none() {
        st.cal.pick = Some(feeds::start_pick(ctx.clone(), feeds::PickKind::Calendar));
    }
}

/// Read and parse a calendar file, then ask where its events go.
pub fn open_import_file(st: &mut AppState, path: &Path) {
    let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "calendar".into());
    match feeds::read_calendar_file(path).and_then(|text| ics::parse(&text)) {
        Ok(data) if data.events.is_empty() => st.toast(format!("\u{201c}{file}\u{201d} has no events to import")),
        Ok(data) => {
            let stem = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let new_name = data.name.clone().unwrap_or(stem);
            st.cal.import = Some(Import { file, data, into: None, new_name });
        }
        Err(e) => st.toast_err(format!("Could not import \u{201c}{file}\u{201d}: {e}")),
    }
}

/// `.ics` files dropped onto the window open the import dialog.
pub fn dropped_files(ctx: &egui::Context, st: &mut AppState) {
    if !st.settings.calendar_section {
        return;
    }
    let dropped = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
    if let Some(path) = dropped {
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ics")) {
            st.section = crate::state::Section::Calendar;
            open_import_file(st, &path);
        } else {
            st.toast("Drop an .ics calendar file to import its events.");
        }
    }
}

fn import_dialog(ctx: &egui::Context, st: &mut AppState) {
    let Some(mut imp) = st.cal.import.take() else { return };
    let mut done = None;
    let local: Vec<(Id, String)> = st.events.calendars_sorted().iter().filter(|c| !c.read_only()).map(|c| (c.id, c.name.clone())).collect();
    let modal = egui::Modal::new(EId::new("magnetite.import")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading("Import events");
        ui.add_space(4.0);
        let n = imp.data.events.len();
        let repeating = imp.data.events.iter().filter(|e| e.repeat.is_some()).count();
        let mut summary = format!("\u{201c}{}\u{201d} has {n} event{}", widgets::ellipsize(&imp.file, 40), if n == 1 { "" } else { "s" });
        if repeating > 0 {
            summary.push_str(&format!(", {repeating} of them repeating"));
        }
        summary.push('.');
        ui.label(summary);
        if imp.data.simplified > 0 {
            ui.label(RichText::new(format!(
                "{} repeating event{} use a rule Magnetite can't repeat, so only the first date is added.",
                imp.data.simplified,
                if imp.data.simplified == 1 { "" } else { "s" }
            )).small().weak());
        }
        if !imp.data.complete {
            ui.label(RichText::new("The file seems to be cut off, so some events may be missing.").small().weak());
        }
        if imp.data.truncated {
            ui.label(RichText::new(format!("Only the first {} events are imported.", ics::MAX_EVENTS)).small().weak());
        }
        ui.add_space(8.0);
        ui.label("Add them to");
        ui.radio_value(&mut imp.into, None, "A new calendar");
        if imp.into.is_none() {
            ui.horizontal(|ui| {
                ui.add_space(22.0);
                ui.add(TextBox::new(egui::TextEdit::singleline(&mut imp.new_name).hint_text("Calendar name").desired_width(220.0)));
            });
        }
        for (id, name) in &local {
            ui.radio_value(&mut imp.into, Some(*id), name.as_str());
        }
        ui.add_space(4.0);
        ui.label(RichText::new("Events imported again later update instead of doubling up.").small().weak());
        ui.add_space(10.0);
        let (ok, cancel) = buttons(ui, "Import", imp.into.is_some() || !imp.new_name.trim().is_empty(), false);
        if ok {
            done = Some(true);
        } else if cancel {
            done = Some(false);
        }
    });
    if modal.should_close() && done.is_none() {
        done = Some(false);
    }
    match done {
        Some(true) => {
            let cal = imp.into.unwrap_or_else(|| {
                let n = st.events.calendars.len();
                let color = imp.data.color.unwrap_or(events::CALENDAR_COLORS[n % events::CALENDAR_COLORS.len()]);
                st.events.add_calendar(&imp.new_name, color)
            });
            let name = st.events.calendar(cal).map(|c| c.name.clone()).unwrap_or_default();
            let mut list = std::mem::take(&mut imp.data.events);
            // Alerts for occurrences already past stay quiet.
            for e in &mut list {
                e.alerted = Some(st.now);
            }
            let (added, updated) = st.events.import(cal, list);
            let mut msg = format!("Imported {added} event{} into \u{201c}{name}\u{201d}", if added == 1 { "" } else { "s" });
            if updated > 0 {
                msg.push_str(&format!(" ({updated} updated)"));
            }
            st.toast_ok(msg);
        }
        Some(false) => {}
        None => st.cal.import = Some(imp),
    }
}

// ----- subscribe ---------------------------------------------------------------

pub fn open_subscribe(st: &mut AppState) {
    if st.cal.subscribe.is_none() {
        st.cal.subscribe = Some(Subscribe { refresh_min: events::DEFAULT_REFRESH_MIN, ..Default::default() });
    }
}

// Drop the undo history as well as the form. A new subscription must
// never be able to undo its way into the previous private address.
fn forget_subscription_field(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(EId::new("magnetite.subscribe.url")));
}

fn subscribe_dialog(ctx: &egui::Context, st: &mut AppState) {
    let Some(mut form) = st.cal.subscribe.take() else { return };
    let mut done = None;
    let mut submit = false;
    let modal = egui::Modal::new(EId::new("magnetite.subscribe")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(440.0);
        ui.heading("Subscribe to a calendar");
        ui.add_space(4.0);
        ui.label("Paste the calendar\u{2019}s iCal address. Its events appear here and stay up to date.");
        ui.add_space(6.0);
        let id = EId::new("magnetite.subscribe.url");
        let r = ui.add_enabled(
            !form.busy,
            TextBox::new(egui::TextEdit::singleline(&mut form.url).password(!form.reveal_url).id(id).hint_text("https://\u{2026} or webcal://\u{2026}").desired_width(f32::INFINITY)),
        );
        ui.add_enabled(!form.busy, egui::Checkbox::new(&mut form.reveal_url, "Show private address"));
        if form.url.is_empty() && !r.has_focus() && !r.lost_focus() && !form.busy {
            r.request_focus();
        }
        if r.changed() {
            form.error = None;
        }
        submit |= r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Name");
            ui.add_enabled(!form.busy, TextBox::new(egui::TextEdit::singleline(&mut form.name).hint_text("From the calendar").desired_width(160.0)));
            ui.label("Refresh");
            // Locked while the link is checked: that check already carries the choice.
            ui.add_enabled_ui(!form.busy, |ui| {
                egui::ComboBox::from_id_salt("magnetite.subscribe.refresh").selected_text(refresh_label(form.refresh_min)).show_ui(ui, |ui| {
                    for m in REFRESH_CHOICES {
                        ui.selectable_value(&mut form.refresh_min, m, refresh_label(m));
                    }
                });
            });
        });
        ui.add_space(6.0);
        egui::CollapsingHeader::new(RichText::new("Where to find the address").small()).id_salt("magnetite.subscribe.help").show(ui, |ui| {
            for line in [
                "Google Calendar: Settings \u{203a} pick the calendar \u{203a} Integrate calendar \u{203a} Secret address in iCal format.",
                "Outlook: Settings \u{203a} Calendar \u{203a} Shared calendars \u{203a} Publish a calendar \u{203a} ICS link.",
                "iCloud: share the calendar as a Public Calendar and copy its link.",
                "Canvas: Calendar \u{203a} Calendar Feed.",
            ] {
                ui.label(RichText::new(line).small());
            }
        });
        ui.label(
            RichText::new("Anyone with this link may be able to read your calendar. Magnetite saves the address locally and uses it to refresh events.")
                .small()
                .weak(),
        );
        if let Some(e) = &form.error {
            ui.add_space(4.0);
            ui.colored_label(theme::palette(ui, &st.settings).danger, e);
        }
        ui.add_space(10.0);
        if form.busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking the link\u{2026}");
                if ui.button("Cancel").clicked() {
                    done = Some(false);
                }
            });
        } else {
            let (ok, cancel) = buttons(ui, "Subscribe", !form.url.trim().is_empty(), false);
            submit |= ok;
            if cancel {
                done = Some(false);
            }
        }
    });
    if modal.should_close() && done.is_none() {
        done = Some(false);
    }
    if submit && !form.busy {
        match feeds::normalize_url(&form.url) {
            Ok(url) if st.events.calendars.iter().any(|c| c.feed.as_ref().is_some_and(|f| f.url == url)) => {
                form.error = Some("You\u{2019}re already subscribed to this calendar.".into());
            }
            Ok(url) => {
                form.busy = true;
                form.error = None;
                let target = FetchTarget::New { url: url.clone(), name: form.name.trim().to_string(), refresh_min: form.refresh_min };
                st.cal.fetches.retain(|f| !matches!(f.target, FetchTarget::New { .. }));
                st.cal.fetches.push(Fetch { target, rx: feeds::start_fetch(url, ctx.clone()) });
            }
            Err(e) => form.error = Some(e),
        }
    }
    match done {
        Some(_) => {
            st.cal.fetches.retain(|f| !matches!(f.target, FetchTarget::New { .. }));
            forget_subscription_field(ctx);
        }
        None => st.cal.subscribe = Some(form),
    }
}

/// Fetch a subscribed calendar now.
pub fn refresh(ctx: &egui::Context, st: &mut AppState, id: Id) {
    if st.cal.refreshing(id) {
        return;
    }
    let Some(url) = st.events.calendar(id).and_then(|c| c.feed.as_ref()).map(|f| f.url.clone()) else { return };
    st.cal.tried.insert(id, Instant::now());
    st.cal.fetches.push(Fetch { target: FetchTarget::Calendar(id), rx: feeds::start_fetch(url, ctx.clone()) });
}

fn finish_fetch(ctx: &egui::Context, st: &mut AppState, target: FetchTarget, result: Option<feeds::Fetched>) {
    let result = result.unwrap_or_else(|| Err("The download stopped unexpectedly.".into()));
    // A calendar cut off mid-download would drop the events it no longer has.
    let result = result.and_then(|d| if d.complete { Ok(d) } else { Err("The download was incomplete. The last copy is kept.".into()) });
    match target {
        FetchTarget::Calendar(id) => {
            let Some(cal) = st.events.calendar(id) else { return };
            let name = cal.name.clone();
            match result {
                Ok(data) => {
                    st.events.replace_feed_events(id, data.events);
                    if let Some(f) = st.events.calendar_mut(id).and_then(|c| c.feed.as_mut()) {
                        f.fetched = Some(st.now);
                        f.error = None;
                    }
                }
                Err(e) => {
                    let first = st.events.calendar(id).and_then(|c| c.feed.as_ref()).is_some_and(|f| f.error.is_none());
                    if let Some(f) = st.events.calendar_mut(id).and_then(|c| c.feed.as_mut()) {
                        f.error = Some(e.clone());
                    }
                    if first {
                        st.toast_err(format!("Could not update \u{201c}{name}\u{201d}: {e}"));
                    }
                }
            }
        }
        FetchTarget::New { url, name, refresh_min } => {
            // The form may have been closed meanwhile.
            let Some(form) = st.cal.subscribe.as_mut() else { return };
            match result {
                Ok(data) => {
                    let n = st.events.calendars.len();
                    let color = data.color.unwrap_or(events::CALENDAR_COLORS[n % events::CALENDAR_COLORS.len()]);
                    let title = if !name.is_empty() {
                        name
                    } else {
                        data.name.clone().unwrap_or_else(|| feeds::display_url(&url).trim_end_matches("/\u{2026}").to_string())
                    };
                    let id = st.events.add_calendar(&title, color);
                    if let Some(c) = st.events.calendar_mut(id) {
                        c.feed = Some(Feed { url, refresh_min, fetched: Some(st.now), error: None });
                    }
                    let count = data.events.len();
                    st.events.replace_feed_events(id, data.events);
                    st.cal.tried.insert(id, Instant::now());
                    st.cal.subscribe = None;
                    forget_subscription_field(ctx);
                    st.section = crate::state::Section::Calendar;
                    st.toast_ok(format!("Subscribed to \u{201c}{title}\u{201d} ({count} event{})", if count == 1 { "" } else { "s" }));
                }
                Err(e) => {
                    form.busy = false;
                    form.error = Some(e);
                }
            }
        }
    }
}

// ----- export ------------------------------------------------------------------

pub fn open_export(st: &mut AppState) {
    let calendars = st.events.calendars_sorted().iter().map(|c| (c.id, !c.read_only())).collect();
    st.cal.export = Some(Export { calendars, tasks: st.settings.tasks_section });
}

fn export_dialog(ctx: &egui::Context, st: &mut AppState) {
    let Some(mut x) = st.cal.export.take() else { return };
    let mut done = None;
    let names: HashMap<Id, (String, bool)> = st.events.calendars.iter().map(|c| (c.id, (c.name.clone(), c.read_only()))).collect();
    let modal = egui::Modal::new(EId::new("magnetite.export")).frame(widgets::dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading("Export calendars");
        ui.add_space(4.0);
        ui.label("Saves an .ics file in your data folder that Google Calendar, Outlook and Apple Calendar can import.");
        ui.add_space(6.0);
        for (id, on) in &mut x.calendars {
            if let Some((name, read_only)) = names.get(id) {
                let label = if *read_only { format!("{name} (subscribed)") } else { name.clone() };
                ui.checkbox(on, label);
            }
        }
        if st.settings.tasks_section {
            ui.checkbox(&mut x.tasks, "Task due dates").on_hover_text("Each task with a due date becomes an event named \u{201c}Due: \u{2026}\u{201d}");
        }
        ui.add_space(4.0);
        ui.label(RichText::new("In Google Calendar, open Settings \u{203a} Import & export \u{203a} Import and choose the file.").small().weak());
        ui.add_space(10.0);
        let any = x.calendars.iter().any(|(_, on)| *on) || x.tasks;
        let (ok, cancel) = buttons(ui, "Export", any, false);
        if ok {
            done = Some(true);
        } else if cancel {
            done = Some(false);
        }
    });
    if modal.should_close() && done.is_none() {
        done = Some(false);
    }
    match done {
        Some(true) => export(st, &x),
        Some(false) => {}
        None => st.cal.export = Some(x),
    }
}

fn export(st: &mut AppState, x: &Export) {
    let chosen: Vec<Id> = x.calendars.iter().filter(|(_, on)| *on).map(|(id, _)| *id).collect();
    let events: Vec<&Event> = st.events.events.iter().filter(|e| chosen.contains(&e.calendar)).collect();
    let tasks: Vec<&crate::model::Task> =
        if x.tasks { st.store.tasks.iter().filter(|t| t.due.is_some() && !t.is_done()).collect() } else { Vec::new() };
    let name = match chosen.as_slice() {
        [one] if !x.tasks => st.events.calendar(*one).map(|c| c.name.clone()).unwrap_or_else(|| "Calendar".into()),
        _ => "Magnetite".to_string(),
    };
    let text = ics::write(&name, &events, &tasks, chrono::Utc::now());
    let count = events.len() + tasks.len();
    let path = st.storage.exports_dir().join(feeds::export_file_name(&name, st.today));
    match crate::storage::atomic_write(&path, text.as_bytes()) {
        Ok(()) => {
            st.toast_ok(format!("Exported {count} item{} to {}", if count == 1 { "" } else { "s" }, path.display()));
            if let Err(e) = feeds::reveal(&path) {
                st.toast_err(format!("Saved, but could not show the file: {e}"));
            }
        }
        Err(e) => st.toast_err(format!("Export failed: {e}")),
    }
}

// ===========================================================================
// Timers: subscriptions, the file picker and event alerts
// ===========================================================================

/// Finish background work, start due refreshes and fire event alerts.
/// Returns how long until something else needs doing.
pub fn tick(ctx: &egui::Context, st: &mut AppState) -> Option<StdDuration> {
    let mut next: Option<StdDuration> = None;
    let want = |next: &mut Option<StdDuration>, d: StdDuration| *next = Some(next.map_or(d, |n| n.min(d)));

    // Finished downloads.
    let mut i = 0;
    while i < st.cal.fetches.len() {
        match feeds::poll(&st.cal.fetches[i].rx) {
            Some(result) => {
                let f = st.cal.fetches.swap_remove(i);
                finish_fetch(ctx, st, f.target, result);
            }
            None => i += 1,
        }
    }
    // The file picker.
    if let Some(rx) = &st.cal.pick {
        if let Some(result) = feeds::poll(rx) {
            st.cal.pick = None;
            match result {
                Some(Ok(Some(path))) => {
                    st.section = crate::state::Section::Calendar;
                    open_import_file(st, &path);
                }
                Some(Ok(None)) => {}
                Some(Err(e)) => st.toast(e),
                None => st.toast("The file chooser closed unexpectedly."),
            }
        }
    }
    if !st.settings.calendar_section {
        return next;
    }

    // Subscriptions due for a refresh.
    let mut due = Vec::new();
    for calendar in &st.events.calendars {
        let Some(feed) = &calendar.feed else { continue };
        if feed.refresh_min == 0 || st.cal.refreshing(calendar.id) { continue; }
        let wait = feed.fetched.map_or(StdDuration::ZERO, |at| {
            ((at - st.now) + Duration::minutes(i64::from(feed.refresh_min))).to_std().unwrap_or_default()
        });
        let backoff = st.cal.tried.get(&calendar.id).map_or(StdDuration::ZERO, |t| RETRY_AFTER.saturating_sub(t.elapsed()));
        let wait = wait.max(backoff);
        if wait.is_zero() {
            due.push(calendar.id);
        } else {
            want(&mut next, wait.max(StdDuration::from_secs(1)));
        }
    }
    for id in due {
        refresh(ctx, st, id);
    }

    if let Some(d) = event_alerts(st) {
        want(&mut next, d);
    }
    next
}

/// Fire alerts that came due. Returns the time until the next one.
fn event_alerts(st: &mut AppState) -> Option<StdDuration> {
    let now = st.now;
    let checked = st.cal.alerts_checked.replace(now);
    let from = now - Duration::hours(ALERT_GRACE_HOURS);
    let until = now + Duration::days(8);
    let mut next: Option<NaiveDateTime> = None;
    let mut fire: Vec<(Id, NaiveDateTime)> = Vec::new();
    let mut starts = Vec::new();
    for e in st.events.events.iter().filter(|e| e.alert_min.is_some()) {
        if !st.events.is_visible(e.calendar) {
            continue;
        }
        let lead = Duration::minutes(i64::from(e.alert_min.unwrap_or(0)));
        starts.clear();
        e.occurrences(from, until + lead, &mut starts);
        for &s in &starts {
            if e.alerted.is_some_and(|a| a >= s) {
                continue;
            }
            let mut at = s - lead;
            // Made or moved too late for that: alert as it starts instead,
            // never the moment it is saved.
            if let Some(checked) = checked.filter(|c| at <= *c) {
                if s <= checked {
                    continue;
                }
                at = s;
            }
            if at <= now {
                // Not for something that is already over.
                if s + e.duration().max(Duration::minutes(1)) > now {
                    fire.push((e.id, s));
                }
            } else {
                next = Some(next.map_or(at, |n| n.min(at)));
                break;
            }
        }
    }
    if !fire.is_empty() {
        let mut shown = 0;
        for &(id, s) in &fire {
            let Some(e) = st.events.event_mut(id) else { continue };
            e.alerted = Some(e.alerted.map_or(s, |a| a.max(s)));
            let title = e.title.clone();
            let body = alert_body(st, id, s);
            if !st.event_alerts.contains(&(id, s)) {
                st.event_alerts.push((id, s));
            }
            if st.settings.notifications && shown < 3 {
                crate::reminders::notify(&title, &body);
                shown += 1;
            }
        }
        let excess = st.event_alerts.len().saturating_sub(MAX_EVENT_ALERTS);
        st.event_alerts.drain(..excess);
        return Some(StdDuration::ZERO);
    }
    next.map(|at| (at - now).to_std().unwrap_or(StdDuration::ZERO).max(StdDuration::from_secs(1)))
}

/// "Starts in 10 min \u{b7} Room 204" for an alert.
pub fn alert_body(st: &AppState, id: Id, start: NaiveDateTime) -> String {
    let Some(e) = st.events.event(id) else { return String::new() };
    let mins = (start - st.now).num_minutes();
    let when = match mins {
        ..=0 if e.all_day => "Today".to_string(),
        ..=0 => format!("Started at {}", widgets::friendly_time(start.time())),
        1..=59 => format!("Starts in {mins} min"),
        _ if e.all_day => widgets::friendly_date(start.date(), st.today),
        _ => format!("{} at {}", widgets::friendly_date(start.date(), st.today), widgets::friendly_time(start.time())),
    };
    if e.location.is_empty() { when } else { format!("{when} \u{b7} {}", e.location) }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_is_masked_and_forgets_its_undo_history_on_close() {
        let root = std::env::temp_dir().join(format!("magnetite-private-feed-{}", std::process::id()));
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let ctx = egui::Context::default();
        let id = EId::new("magnetite.subscribe.url");
        open_subscribe(&mut st);
        let address = "https://example.org/private-calendar.ics";
        st.cal.subscribe.as_mut().unwrap().url = address.to_owned();
        let frame = |st: &mut AppState, events| {
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| subscribe_dialog(&ctx, st))
        };
        frame(&mut st, vec![]);
        let visible = |out: egui::FullOutput| out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains(address))
        });
        assert!(!visible(frame(&mut st, vec![])));
        st.cal.subscribe.as_mut().unwrap().reveal_url = true;
        assert!(visible(frame(&mut st, vec![])));
        assert!(egui::text_edit::TextEditState::load(&ctx, id).is_some());
        frame(&mut st, vec![egui::Event::Key {
            key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        }]);
        assert!(st.cal.subscribe.is_none());
        assert!(egui::text_edit::TextEditState::load(&ctx, id).is_none());
        open_subscribe(&mut st);
        assert!(!st.cal.subscribe.unwrap().reveal_url);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manual_feed_waits_for_a_request_even_before_its_first_refresh() {
        let root = std::env::temp_dir().join(format!("magnetite-manual-feed-{}", std::process::id()));
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        let id = st.events.add_calendar("School", [0; 3]);
        st.events.calendar_mut(id).unwrap().feed = Some(Feed {
            url: String::new(), refresh_min: 0, fetched: None, error: None,
        });
        let ctx = egui::Context::default();
        assert_eq!(tick(&ctx, &mut st), None);
        assert!(!st.cal.refreshing(id));
        refresh(&ctx, &mut st, id);
        assert!(st.cal.refreshing(id));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_event_made_too_late_alerts_as_it_starts() {
        let root = std::env::temp_dir().join(format!("magnetite-late-alert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = AppState::new(crate::storage::Storage::new(root.clone()));
        st.settings.notifications = false;
        let now = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap().and_hms_opt(10, 0, 0).unwrap();
        st.now = now;
        assert_eq!(event_alerts(&mut st), None);
        let mut add = |start: NaiveDateTime| {
            let mut e = Event::new(st.events.writable_default(), "Class", start, start + Duration::hours(1));
            e.alert_min = Some(10);
            st.events.insert(e)
        };
        let soon = add(now + Duration::minutes(5));
        let later = add(now + Duration::minutes(30));
        add(now - Duration::minutes(5)); // already under way
        st.now = now + Duration::seconds(1);
        assert_eq!(event_alerts(&mut st), Some(StdDuration::from_secs(299)));
        assert!(st.event_alerts.is_empty());
        st.now = now + Duration::minutes(5);
        event_alerts(&mut st);
        assert_eq!(st.event_alerts, vec![(soon, now + Duration::minutes(5))]);
        st.now = now + Duration::minutes(21); // the computer slept past 10:20
        event_alerts(&mut st);
        assert_eq!(st.event_alerts.last(), Some(&(later, now + Duration::minutes(30))));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn labels() {
        assert_eq!(refresh_label(60), "Every hour");
        assert_eq!(refresh_label(360), "Every 6 hours");
        assert_eq!(refresh_label(1440), "Every day");
        assert_eq!(refresh_label(0), "Only when I ask");
        let now = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap().and_hms_opt(12, 0, 0).unwrap();
        assert_eq!(relative(now - Duration::minutes(5), now), "5 min ago");
        assert_eq!(relative(now - Duration::hours(3), now), "3 h ago");
        assert_eq!(relative(now, now), "just now");
    }
}

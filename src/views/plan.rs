//! The Plan view (Tasks): what you mean to get done each day, shown a day,
//! a week or a month at a time.
//!
//! * The plan (`crate::plan`) only points at tasks. A planned task is the
//!   same task in its own list: completing, renaming or deleting it anywhere
//!   shows here, and taking it off a day changes nothing about it.
//! * **Day** lists the day's tasks, then a field that plans an existing task
//!   (type a few letters; Enter takes the first match, ↓ another one or a
//!   new task) or adds a new one. Today also shows
//!   what was planned on earlier days and isn't done ("From earlier").
//!   **Week** shows seven columns and **Month** the 6×7 grid; their "+ Add"
//!   opens the same field over the day.
//! * **To plan** lists the open tasks of the sidebar's selection that aren't
//!   planned, filtered like the other views. Drag one onto a day, or press
//!   its plus button to plan it on the selected day. Drag planned tasks within a day to
//!   reorder them, onto another day to move them, and back onto the tray to
//!   take them off the plan.
//! * Keys while nothing has focus: ←/→ (and ↑/↓ in Month) select a day,
//!   PgUp/PgDn change the period, T goes to today, D/W/M switch the span,
//!   Enter adds to the selected day.
//!
//! The shown period and selected day live in egui temp memory; the span
//! and the tray's visibility are saved in Settings.

use std::collections::HashMap;

use chrono::{Datelike, NaiveDate};
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CursorIcon, FontId, Id as EId, Key, LayerId, Layout, Modifiers, Order, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, UiBuilder,
};

use super::calendar::{add_days, first_of_month, in_range, iso_week, is_weekend, month_grid_start, month_title, week_start, week_title, weekday_names, MONTH_DAYS};
use super::list::{paint_check_circle, toggle_done_with_toast};
use super::DragTask;
use crate::icons::{self, Icon};
use crate::model::{self, Id, Task};
use crate::plan::{self, Span};
use crate::state::{AppState, Selection, Smart};
use crate::theme::{self, Palette};
use crate::widgets;

const STATE_ID: &str = "magnetite.plan";
/// A task row in the Day page.
const ROW_H: f32 = 36.0;
/// A row in the tray.
const TRAY_ROW_H: f32 = 30.0;
/// A one-line task in a month cell.
const CHIP_H: f32 = 18.0;
const CHIP_GAP: f32 = 2.0;
/// Most existing tasks the add field offers.
const MAX_SUGGESTIONS: usize = 6;
/// The tray goes beside the days when they keep this much width (a day's
/// list; seven columns), else under them.
const DAY_MIN_W: f32 = 400.0;
const WEEK_MIN_W: f32 = 680.0;

/// Drag-and-drop payload for a planned task: the task and the day it is
/// dragged from. (A task from the tray is a [`DragTask`], so it can also be
/// dropped on a list in the sidebar.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragPlanned {
    pub task: Id,
    pub day: NaiveDate,
}

// ---------------------------------------------------------------------------
// View state (egui temp memory)
// ---------------------------------------------------------------------------

/// The text of an add field and the suggestion picked with the arrow keys.
#[derive(Clone, Debug, Default)]
struct Field {
    text: String,
    pick: Option<usize>,
}

/// The add field opened over a week column or a month cell.
#[derive(Clone, Debug)]
struct Popup {
    day: NaiveDate,
    pos: Pos2,
    field: Field,
    /// First frame: ignore the click that opened it.
    fresh: bool,
    /// Focus the field until it has focus (a new area is laid out unseen,
    /// and can't take focus, on its first frame).
    focus: bool,
}

#[derive(Clone, Debug)]
struct PlanState {
    /// Any day of the shown period.
    anchor: NaiveDate,
    /// The day the tray's + and Enter plan on; always in the shown period.
    selected: NaiveDate,
    /// `today` last frame, to follow the date overnight.
    seen_today: NaiveDate,
    /// The Day page's own add field.
    field: Field,
    popup: Option<Popup>,
    /// Give the Day page's field the keyboard on the next frame.
    focus_field: bool,
}

impl PlanState {
    fn new(today: NaiveDate) -> Self {
        Self { anchor: today, selected: today, seen_today: today, field: Field::default(), popup: None, focus_field: false }
    }

    /// First shown day and how many are shown.
    fn range(&self, span: Span, monday: bool) -> (NaiveDate, usize) {
        match span {
            Span::Day => (self.anchor, 1),
            Span::Week => (week_start(self.anchor, monday), 7),
            Span::Month => (month_grid_start(self.anchor, monday), MONTH_DAYS),
        }
    }

    fn visible(&self, span: Span, d: NaiveDate, monday: bool) -> bool {
        let (start, n) = self.range(span, monday);
        in_range(d, start, n)
    }

    /// Previous or next period; the selected day moves along.
    fn go(&mut self, span: Span, dir: i32, monday: bool) {
        let shift = |d: NaiveDate| match span {
            Span::Day => add_days(d, i64::from(dir)),
            Span::Week => add_days(d, 7 * i64::from(dir)),
            Span::Month => model::add_months(d, dir),
        };
        self.anchor = shift(self.anchor);
        self.selected = shift(self.selected);
        if span == Span::Day {
            self.selected = self.anchor;
        } else if !self.visible(span, self.selected, monday) {
            self.selected = if span == Span::Month { first_of_month(self.anchor) } else { self.range(span, monday).0 };
        }
    }

    fn go_today(&mut self, today: NaiveDate) {
        self.anchor = today;
        self.selected = today;
    }

    /// Select a day, showing its period if it isn't shown.
    fn select(&mut self, span: Span, d: NaiveDate, monday: bool) {
        self.selected = d;
        let leave_month = span == Span::Month && (d.month(), d.year()) != (self.anchor.month(), self.anchor.year());
        if span == Span::Day || leave_month || !self.visible(span, d, monday) {
            self.anchor = d;
        }
    }

    /// Overnight, move along with the date, unless something is being typed
    /// in the Day page's field: it stays on the day it was meant for.
    fn follow_today(&mut self, span: Span, today: NaiveDate, monday: bool) {
        if self.seen_today == today || !self.field.text.trim().is_empty() {
            return;
        }
        if self.selected == self.seen_today {
            self.selected = today;
            if span == Span::Day || !self.visible(span, today, monday) {
                self.anchor = today;
            }
        }
        self.seen_today = today;
    }
}

// ---------------------------------------------------------------------------
// What a frame asks for (applied after drawing)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dragged {
    /// A task from the tray.
    Task(Id),
    Planned(DragPlanned),
}

impl Dragged {
    fn task(self) -> Id {
        match self {
            Dragged::Task(id) => id,
            Dragged::Planned(p) => p.task,
        }
    }

    fn now(ctx: &egui::Context) -> Option<Self> {
        if let Some(p) = egui::DragAndDrop::payload::<DragPlanned>(ctx) {
            return Some(Dragged::Planned(*p));
        }
        egui::DragAndDrop::payload::<DragTask>(ctx).map(|p| Dragged::Task(p.0))
    }

    fn take(ctx: &egui::Context) -> Option<Self> {
        let planned = egui::DragAndDrop::has_payload_of_type::<DragPlanned>(ctx);
        if planned {
            return egui::DragAndDrop::take_payload::<DragPlanned>(ctx).map(|p| Dragged::Planned(*p));
        }
        if egui::DragAndDrop::has_payload_of_type::<DragTask>(ctx) {
            return egui::DragAndDrop::take_payload::<DragTask>(ctx).map(|p| Dragged::Task(p.0));
        }
        None
    }
}

/// Where a drag lands: a day (before a task, else last) or the tray.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Target {
    day: Option<NaiveDate>,
    before: Option<Id>,
    mark: Mark,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Line { y: f32, x0: f32, x1: f32 },
    Outline(Rect),
}

/// Drag and drop for one frame.
struct Drops {
    dragged: Option<Dragged>,
    pointer: Option<Pos2>,
    target: Option<Target>,
}

impl Drops {
    fn new(ctx: &egui::Context) -> Self {
        let dragged = Dragged::now(ctx);
        let pointer = dragged.and_then(|_| ctx.pointer_hover_pos());
        Self { dragged, pointer, target: None }
    }

    /// A day's area (`rect`) holding `rows`: a drop there goes between them,
    /// marked at `empty_y` when there are none.
    fn day(&mut self, ui: &egui::Ui, rect: Rect, day: NaiveDate, rows: &[(Id, Rect)], empty_y: f32) {
        let (Some(dragged), Some(p)) = (self.dragged, self.pointer) else { return };
        if !ui.clip_rect().intersect(rect).contains(p) {
            return;
        }
        let others = rows.iter().filter(|(id, _)| *id != dragged.task());
        let mut before = None;
        let mut y = None;
        let mut last_bottom = None;
        for (id, r) in others {
            if p.y < r.center().y {
                before = Some(*id);
                y = Some(r.top() - 1.0);
                break;
            }
            last_bottom = Some(r.bottom() + 1.0);
        }
        let y = y.or(last_bottom).unwrap_or(empty_y);
        let (x0, x1) = rows.first().map_or((rect.left() + 6.0, rect.right() - 6.0), |(_, r)| (r.left() + 2.0, r.right() - 2.0));
        self.target = Some(Target { day: Some(day), before, mark: Mark::Line { y, x0, x1 } });
    }

    /// A month cell: a drop there goes last in the day.
    fn cell(&mut self, ui: &egui::Ui, rect: Rect, day: NaiveDate) {
        let (Some(_), Some(p)) = (self.dragged, self.pointer) else { return };
        if ui.clip_rect().intersect(rect).contains(p) {
            self.target = Some(Target { day: Some(day), before: None, mark: Mark::Outline(rect.shrink(1.0)) });
        }
    }

    /// The tray takes planned tasks off the plan.
    fn tray(&mut self, ui: &egui::Ui, rect: Rect) {
        let (Some(Dragged::Planned(_)), Some(p)) = (self.dragged, self.pointer) else { return };
        if ui.clip_rect().intersect(rect).contains(p) {
            self.target = Some(Target { day: None, before: None, mark: Mark::Outline(rect.shrink(1.0)) });
        }
    }

    /// Show where the drop goes; take it if the button was let go.
    fn finish(self, ctx: &egui::Context, pal: &Palette, acts: &mut Acts) {
        let Some(target) = self.target else { return };
        let painter = ctx.layer_painter(LayerId::new(Order::Foreground, EId::new("plan_drop_mark")));
        match target.mark {
            Mark::Line { y, x0, x1 } => {
                painter.hline(x0..=x1, y, Stroke::new(2.0, pal.accent));
                painter.circle_stroke(pos2(x0, y), 3.0, Stroke::new(2.0, pal.accent));
            }
            Mark::Outline(r) => {
                painter.rect_filled(r, theme::radius(), pal.accent.gamma_multiply(0.12));
                painter.rect_stroke(r, theme::radius(), Stroke::new(2.0, pal.accent), StrokeKind::Inside);
            }
        }
        if ctx.input(|i| i.pointer.any_released()) {
            if let Some(dragged) = Dragged::take(ctx) {
                acts.drop = Some((dragged, target.day, target.before));
            }
        }
    }
}

/// Where a task row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Planned on this day.
    Day(NaiveDate),
    /// Planned on this earlier day and not done: shown under today.
    Carried(NaiveDate),
    /// Not planned (the tray).
    Tray,
}

#[derive(Default)]
struct Acts {
    toggle: Option<(Id, Place)>,
    open_task: Option<Id>,
    select_day: Option<NaiveDate>,
    /// Show this day on its own.
    open_day: Option<NaiveDate>,
    plan: Option<(Id, NaiveDate)>,
    /// A new task, planned on the day.
    add: Option<(NaiveDate, String)>,
    drop: Option<(Dragged, Option<NaiveDate>, Option<Id>)>,
    carry: Option<(Id, NaiveDate)>,
    carry_all: bool,
    popup: Option<(NaiveDate, Pos2)>,
    span: Option<Span>,
}

impl Acts {
    fn asked(&self) -> bool {
        self.toggle.is_some()
            || self.open_task.is_some()
            || self.select_day.is_some()
            || self.open_day.is_some()
            || self.plan.is_some()
            || self.add.is_some()
            || self.drop.is_some()
            || self.carry.is_some()
            || self.carry_all
            || self.popup.is_some()
            || self.span.is_some()
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn show(ui: &mut egui::Ui, st: &mut AppState) {
    let ctx = ui.ctx().clone();
    let sid = EId::new(STATE_ID);
    let monday = st.settings.week_starts_monday;
    let span = st.settings.plan_span();
    let mut ps = ctx.data(|d| d.get_temp::<PlanState>(sid)).unwrap_or_else(|| PlanState::new(st.today));
    ps.follow_today(span, st.today, monday);
    // The week may start on another day now: keep the selected day shown.
    if !ps.visible(span, ps.selected, monday) {
        ps.anchor = ps.selected;
    }
    let pal = theme::palette(ui, &st.settings);
    let mut acts = Acts::default();

    keyboard(&ctx, st, &mut ps, span, monday, &mut acts);
    if let Some(s) = acts.span.take() {
        set_span(st, &mut ps, s);
    }
    let span = st.settings.plan_span();
    let index: HashMap<Id, usize> = st.store.tasks.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
    let carried = st.plan.carried(st.today, &st.store);
    toolbar(ui, st, &mut ps, span, monday, carried.len(), &index, &pal, &mut acts);
    ui.add_space(4.0);

    let avail = ui.available_rect_before_wrap();
    let min_w = if span == Span::Day { DAY_MIN_W } else { WEEK_MIN_W };
    let (main, tray_rect) = split(avail, st.settings.plan_tray, min_w);
    let mut drops = Drops::new(&ctx);
    let (start, _) = ps.range(span, monday);
    let selected_rect = match span {
        Span::Day => {
            let carried: &[(NaiveDate, Id)] = if ps.anchor == st.today { &carried } else { &[] };
            day_page(ui, st, &mut ps, main, carried, &index, &mut drops, &pal, &mut acts);
            None
        }
        Span::Week => week_board(ui, st, &ps, main, start, &index, &mut drops, &pal, &mut acts),
        Span::Month => month_grid(ui, st, &ps, main, start, &index, &mut drops, &pal, &mut acts),
    };
    if let Some(r) = tray_rect {
        tray(ui, st, &ps, r, &mut drops, &pal, &mut acts);
    }
    ui.advance_cursor_after_rect(avail);
    drops.finish(&ctx, &pal, &mut acts);

    // Enter in Week or Month: the add field opens over the selected day.
    let asked = std::mem::take(&mut ps.focus_field);
    if asked && span != Span::Day && acts.popup.is_none() && ps.popup.is_none() {
        if let Some(r) = selected_rect {
            acts.popup = Some((ps.selected, r.left_top() + vec2(4.0, 24.0)));
        }
    }
    // What was asked is applied after drawing: draw it once more.
    if acts.asked() {
        ctx.request_repaint();
    }
    apply(st, &mut ps, span, monday, acts);
    add_popup(&ctx, st, &mut ps, &pal);
    ctx.data_mut(|d| d.insert_temp(sid, ps));
}

fn set_span(st: &mut AppState, ps: &mut PlanState, span: Span) {
    if st.settings.plan_span() != span {
        st.settings.plan_span = span.id().to_owned();
        st.settings_dirty = true;
        ps.anchor = ps.selected;
        ps.popup = None;
    }
}

/// The days' area and the tray's: beside them when the days keep `min_w`,
/// else under them, or none when there is no room.
fn split(avail: Rect, tray: bool, min_w: f32) -> (Rect, Option<Rect>) {
    const GAP: f32 = 10.0;
    if !tray {
        return (avail, None);
    }
    let w = (avail.width() * 0.27).clamp(220.0, 300.0);
    if avail.width() - w - GAP >= min_w {
        let main = Rect::from_min_max(avail.min, pos2(avail.right() - w - GAP, avail.bottom()));
        return (main, Some(Rect::from_min_max(pos2(avail.right() - w, avail.top()), avail.max)));
    }
    let h = (avail.height() * 0.36).clamp(140.0, 260.0);
    if avail.height() - h - GAP < 200.0 {
        return (avail, None);
    }
    let main = Rect::from_min_max(avail.min, pos2(avail.right(), avail.bottom() - h - GAP));
    (main, Some(Rect::from_min_max(pos2(avail.left(), avail.bottom() - h), avail.max)))
}

/// Plan keys, only while nothing else wants the keyboard.
fn keyboard(ctx: &egui::Context, st: &AppState, ps: &mut PlanState, span: Span, monday: bool, acts: &mut Acts) {
    let busy = ps.popup.is_some()
        || st.palette.open
        || st.show_settings
        || st.confirm.is_some()
        || st.name_dialog.is_some()
        || ctx.memory(|m| m.focused().is_some())
        || egui::Popup::is_any_open(ctx);
    if busy {
        return;
    }
    ctx.input_mut(|i| {
        let mut key = |k: Key| i.consume_key(Modifiers::NONE, k);
        let step = |ps: &mut PlanState, n: i64| ps.select(span, add_days(ps.selected, n), monday);
        if key(Key::ArrowLeft) {
            step(ps, -1);
        }
        if key(Key::ArrowRight) {
            step(ps, 1);
        }
        if span == Span::Month && key(Key::ArrowUp) {
            step(ps, -7);
        }
        if span == Span::Month && key(Key::ArrowDown) {
            step(ps, 7);
        }
        if key(Key::PageUp) {
            ps.go(span, -1, monday);
        }
        if key(Key::PageDown) {
            ps.go(span, 1, monday);
        }
        if key(Key::Home) || key(Key::T) {
            ps.go_today(st.today);
        }
        if key(Key::D) {
            acts.span = Some(Span::Day);
        }
        if key(Key::W) {
            acts.span = Some(Span::Week);
        }
        if key(Key::M) {
            acts.span = Some(Span::Month);
        }
        if key(Key::Enter) {
            ps.focus_field = true;
        }
    });
}

// ---------------------------------------------------------------------------
// Toolbar
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn toolbar(
    ui: &mut egui::Ui,
    st: &mut AppState,
    ps: &mut PlanState,
    span: Span,
    monday: bool,
    carried: usize,
    index: &HashMap<Id, usize>,
    pal: &Palette,
    acts: &mut Acts,
) {
    // Narrower: no summary; narrower still: two rows.
    let roomy = ui.available_width() >= 900.0;
    let compact = ui.available_width() < 640.0;
    let (start, days) = ps.range(span, monday);
    let (planned, done) = count(st, index, start, days);
    let today = st.today;
    let navigation = |ui: &mut egui::Ui, ps: &mut PlanState| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let (prev, next) = match span {
            Span::Day => ("Previous day (PgUp)", "Next day (PgDn)"),
            Span::Week => ("Previous week (PgUp)", "Next week (PgDn)"),
            Span::Month => ("Previous month (PgUp)", "Next month (PgDn)"),
        };
        if icons::button(ui, Icon::Back, false, prev).clicked() {
            ps.go(span, -1, monday);
        }
        let tip = format!("Jump to today, {} (T)", today.format("%A, %B %-d"));
        if icons::text_button(ui, "Today", false, &tip).clicked() {
            ps.go_today(today);
        }
        if icons::button(ui, Icon::Forward, false, next).clicked() {
            ps.go(span, 1, monday);
        }
        ui.add_space(8.0);
        let title = match span {
            Span::Day => day_title(ps.anchor, today),
            Span::Week => week_title(start),
            Span::Month => month_title(ps.anchor),
        };
        ui.add(egui::Label::new(RichText::new(title).size(17.0)).truncate());
        if span == Span::Week && roomy {
            ui.add_space(6.0);
            ui.label(RichText::new(format!("Week {}", iso_week(start, monday))).small().color(pal.muted));
        }
    };
    let rest = |ui: &mut egui::Ui, st: &mut AppState, acts: &mut Acts| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let tip = if st.settings.plan_tray { "Hide the tasks still to plan" } else { "Show the tasks still to plan" };
        if icons::text_button(ui, "To plan", st.settings.plan_tray, tip).clicked() {
            st.settings.plan_tray = !st.settings.plan_tray;
            st.settings_dirty = true;
        }
        let mut chosen = span;
        let options = [
            (Span::Day, Span::Day.label(), "One day (D)".to_owned()),
            (Span::Week, Span::Week.label(), "A week (W)".to_owned()),
            (Span::Month, Span::Month.label(), "A month (M)".to_owned()),
        ];
        if widgets::segmented(ui, &mut chosen, &options, false) {
            acts.span = Some(chosen);
        }
        ui.add_space(4.0);
        // Today's page lists them itself.
        if carried > 0 && !(span == Span::Day && start == today) {
            let text = format!("{carried} unfinished from earlier");
            let r = ui.add(egui::Label::new(RichText::new(text).small().color(pal.warn)).sense(Sense::click()));
            if r.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Show them under today").clicked() {
                acts.open_day = Some(st.today);
            }
            ui.add_space(6.0);
        }
        if roomy || compact {
            let summary = match (planned, done) {
                (0, _) => "Nothing planned".to_owned(),
                (n, d) if span == Span::Day => format!("{d} of {n} done"),
                (n, d) => format!("{n} planned, {d} done"),
            };
            ui.label(RichText::new(summary).small().color(pal.muted));
        }
    };
    if compact {
        ui.horizontal(|ui| navigation(ui, ps));
        ui.horizontal(|ui| ui.with_layout(Layout::right_to_left(Align::Center), |ui| rest(ui, st, acts)));
    } else {
        // The right side first, so a long title is cut short rather than
        // drawn under it.
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                rest(ui, st, acts);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| navigation(ui, ps));
            });
        });
    }
}

/// Relative label or weekday, then the date. Today is also a navigation button.
fn day_title(d: NaiveDate, today: NaiveDate) -> String {
    let date = if d.year() == today.year() { d.format("%B %-d").to_string() } else { d.format("%B %-d, %Y").to_string() };
    match (d - today).num_days() {
        0 => date,
        1 => format!("Tomorrow, {date}"),
        -1 => format!("Yesterday, {date}"),
        _ => format!("{}, {date}", d.format("%A")),
    }
}

/// Planned and done on the `days` days from `start`.
fn count(st: &AppState, index: &HashMap<Id, usize>, start: NaiveDate, days: usize) -> (usize, usize) {
    let mut planned = 0;
    let mut done = 0;
    for i in 0..days {
        for e in st.plan.day(add_days(start, i as i64)) {
            if let Some(t) = task(st, index, e.task) {
                planned += 1;
                done += usize::from(plan::is_done(e, t));
            }
        }
    }
    (planned, done)
}

/// A task by id through this frame's index (checked, since a menu can change
/// the store mid-frame).
fn task<'a>(st: &'a AppState, index: &HashMap<Id, usize>, id: Id) -> Option<&'a Task> {
    index.get(&id).and_then(|&i| st.store.tasks.get(i)).filter(|t| t.id == id).or_else(|| st.store.task(id))
}

// ---------------------------------------------------------------------------
// Task rows (Day page and tray)
// ---------------------------------------------------------------------------

/// One task as a row: its checkbox, title and, at the right, where it comes
/// from (its list, due date, or the earlier day it was planned on).
#[allow(clippy::too_many_arguments)]
fn task_row(
    ui: &mut egui::Ui,
    st: &mut AppState,
    rect: Rect,
    id: Id,
    place: Place,
    done: bool,
    plan_on: NaiveDate,
    index: &HashMap<Id, usize>,
    pal: &Palette,
    acts: &mut Acts,
) {
    let row_id = EId::new(("plan_row", id, place_key(place)));
    let resp = ui.interact(rect, row_id, Sense::click_and_drag());
    let check_rect = Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(24.0, 28.0));
    let check = ui.interact(check_rect, row_id.with("check"), Sense::click());
    // The button at the right end of a hovered row: plan it (tray), or move it to today.
    let action = match place {
        Place::Tray => Some(("+", format!("Plan for {}", lower_relative(&widgets::friendly_date(plan_on, st.today))))),
        Place::Carried(_) => Some(("Move to today", "Plan it for today instead".to_owned())),
        Place::Day(_) => None,
    };
    let hovered = ui.rect_contains_pointer(rect) && egui::DragAndDrop::payload::<DragPlanned>(ui.ctx()).is_none() && egui::DragAndDrop::payload::<DragTask>(ui.ctx()).is_none();
    let action_rect = action.as_ref().map(|(label, _)| {
        let w = if *label == "+" { 24.0 } else { ui.painter().layout_no_wrap((*label).to_owned(), FontId::proportional(12.0), Color32::PLACEHOLDER).size().x + 14.0 };
        Rect::from_center_size(pos2(rect.right() - 6.0 - w / 2.0, rect.center().y), vec2(w, 22.0))
    });
    let action_resp = action_rect.filter(|_| hovered).map(|r| ui.interact(r, row_id.with("action"), Sense::click()));
    let dragging = resp.dragged();
    let selected = st.selected_task == Some(id);
    {
        let Some(t) = task(st, index, id) else { return };
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            widgets::paint_item_bg(ui, rect.shrink2(vec2(0.0, 1.0)), selected, hovered && !dragging);
            let alpha = if dragging { 0.4 } else { 1.0 };
            let ring = widgets::priority_color(t.priority, pal).gamma_multiply(alpha);
            paint_check_circle(painter, check_rect.center(), 7.5, ring, done, check.hovered());
            // Right side: what it is about, unless the row's button is there.
            let mut right = rect.right() - 8.0;
            if let (Some(r), true) = (action_rect, hovered) {
                right = r.left() - 4.0;
            } else {
                for (text, color, dot) in row_meta(st, t, place, pal).into_iter().rev() {
                    let g = painter.layout_no_wrap(text, FontId::proportional(12.0), color.gamma_multiply(alpha));
                    let w = g.size().x;
                    if right - w - (rect.left() + 32.0) < 90.0 {
                        break;
                    }
                    painter.galley(pos2(right - w, rect.center().y - g.size().y / 2.0), g, color);
                    right -= w;
                    if let Some(c) = dot {
                        painter.circle_filled(pos2(right - 7.0, rect.center().y), 3.5, c.gamma_multiply(alpha));
                        right -= 12.0;
                    }
                    right -= 10.0;
                }
            }
            let text_color = if done { pal.muted } else { ui.visuals().text_color() }.gamma_multiply(alpha);
            let mut format = TextFormat::simple(FontId::proportional(14.0), text_color);
            if done {
                format.strikethrough = Stroke::new(1.0, text_color);
            }
            let mut job = LayoutJob::single_section(t.title.clone(), format);
            job.wrap = TextWrapping::truncate_at_width((right - rect.left() - 32.0).max(20.0));
            let g = painter.layout_job(job);
            painter.galley(pos2(rect.left() + 32.0, rect.center().y - g.size().y / 2.0), g, text_color);
            if let (Some((label, _)), Some(r), Some(ar)) = (&action, action_rect, &action_resp) {
                let fill = if ar.hovered() { ui.visuals().widgets.hovered.bg_fill } else { ui.visuals().widgets.inactive.weak_bg_fill };
                painter.rect_filled(r, theme::radius(), fill);
                if *label == "+" {
                    icons::paint_sized(painter, r.center(), Icon::Plus, ui.visuals().strong_text_color(), 11.0);
                } else {
                    painter.text(r.center(), Align2::CENTER_CENTER, *label, FontId::proportional(12.0), ui.visuals().strong_text_color());
                }
            }
        }
        if dragging {
            let mut job = LayoutJob::single_section(t.title.clone(), TextFormat::simple(FontId::proportional(12.0), ui.visuals().text_color()));
            job.wrap = TextWrapping::truncate_at_width(220.0);
            let g = ui.painter().layout_job(job);
            super::calendar::drag_preview(ui.ctx(), g, widgets::list_color(&st.store, t.list), pal);
        }
    }
    match place {
        Place::Day(day) | Place::Carried(day) => resp.dnd_set_drag_payload(DragPlanned { task: id, day }),
        Place::Tray => resp.dnd_set_drag_payload(DragTask(id)),
    }
    if let (Some(ar), Some((_, tip))) = (action_resp, &action) {
        if ar.on_hover_text(tip.as_str()).clicked() {
            match place {
                Place::Tray => acts.plan = Some((id, plan_on)),
                Place::Carried(from) => acts.carry = Some((id, from)),
                Place::Day(_) => {}
            }
            return;
        }
    }
    let tip = if done { "Mark not done" } else { "Complete" };
    if check.on_hover_text(tip).clicked() {
        acts.toggle = Some((id, place));
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if resp.double_clicked() && place == Place::Tray {
        acts.plan = Some((id, plan_on));
    } else if resp.clicked() {
        acts.open_task = Some(id);
    }
    resp.context_menu(|ui| row_menu(ui, st, id, place));
}

/// A day's planned tasks that are there to show, each with whether it is
/// done on that day.
fn day_rows(st: &AppState, index: &HashMap<Id, usize>, day: NaiveDate) -> Vec<(Id, bool)> {
    st.plan.day(day).iter().filter_map(|e| task(st, index, e.task).map(|t| (e.task, plan::is_done(e, t)))).collect()
}

fn place_key(place: Place) -> (u8, Option<NaiveDate>) {
    match place {
        Place::Day(d) => (0, Some(d)),
        Place::Carried(d) => (1, Some(d)),
        Place::Tray => (2, None),
    }
}

/// What a row shows at its right: (text, colour, a dot before it).
fn row_meta(st: &AppState, t: &Task, place: Place, pal: &Palette) -> Vec<(String, Color32, Option<Color32>)> {
    let mut out = Vec::new();
    if let Place::Carried(from) = place {
        out.push((format!("from {}", lower_relative(&widgets::friendly_date(from, st.today))), pal.warn, None));
    }
    if let Some((due, color)) = widgets::due_label(t, st.now, pal) {
        out.push((format!("due {}", lower_relative(&due)), color, None));
    }
    if place != Place::Tray || !matches!(st.selection, Selection::List(_)) {
        if let Some(list) = st.store.list(t.list) {
            out.push((list.name.clone(), pal.muted, Some(theme::rgb(list.color))));
        }
    }
    out
}

/// "Today", "Tomorrow" and "Yesterday" in lower case at the start of a
/// date label ("due tomorrow 3pm"); weekdays and dates stay as they are.
fn lower_relative(s: &str) -> String {
    for word in ["Today", "Tomorrow", "Yesterday"] {
        if let Some(rest) = s.strip_prefix(word) {
            if rest.is_empty() || rest.starts_with(' ') {
                return format!("{}{rest}", word.to_lowercase());
            }
        }
    }
    s.to_owned()
}

/// The right-click menu of a planned row: take it off this day, then the
/// menu every task has.
fn row_menu(ui: &mut egui::Ui, st: &mut AppState, id: Id, place: Place) {
    if let Place::Day(day) | Place::Carried(day) = place {
        let label = format!("Take off {}", lower_relative(&widgets::friendly_date(day, st.today)));
        if ui.button(label).clicked() {
            if st.plan.unplan(id, day) {
                st.toast("Taken off the plan. The task is still in its list.");
            }
            ui.close();
        }
        ui.separator();
    }
    super::task_context_menu(ui, st, id);
}

// ---------------------------------------------------------------------------
// Day page
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn day_page(
    ui: &mut egui::Ui,
    st: &mut AppState,
    ps: &mut PlanState,
    rect: Rect,
    carried: &[(NaiveDate, Id)],
    index: &HashMap<Id, usize>,
    drops: &mut Drops,
    pal: &Palette,
    acts: &mut Acts,
) {
    let day = ps.anchor;
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("plan_day").layout(Layout::top_down(Align::Min)));
    let mut rows: Vec<(Id, Rect)> = Vec::new();
    egui::ScrollArea::vertical().id_salt("plan_day_scroll").auto_shrink([false, false]).show(&mut child, |ui| {
        let width = ui.available_width();
        ui.spacing_mut().item_spacing.y = 0.0;
        if !carried.is_empty() {
            ui.horizontal(|ui| {
                ui.set_height(28.0);
                ui.label(RichText::new("From earlier").font(theme::bold(13.0)).color(pal.warn));
                ui.label(RichText::new(carried.len().to_string()).small().color(pal.muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let r = icons::text_button(ui, "Move all to today", false, "Plan every unfinished task from earlier days for today");
                    if r.clicked() {
                        acts.carry_all = true;
                    }
                });
            });
            for &(from, id) in carried {
                let (r, _) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::hover());
                // Carried tasks aren't done, by what carries them.
                task_row(ui, st, r, id, Place::Carried(from), false, day, index, pal, acts);
            }
            ui.add_space(10.0);
            ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top() - 5.0, Stroke::new(1.0, pal.border));
        }
        let entries = day_rows(st, index, day);
        if entries.is_empty() {
            ui.add_space(8.0);
            let how = if st.settings.plan_tray {
                "Drag a task here or type below to add one."
            } else {
                "Type below to find or add a task."
            };
            let what = if day == st.today { "Nothing planned for today yet." } else { "Nothing planned for this day yet." };
            ui.label(RichText::new(what).color(pal.muted)).on_hover_text(how);
            ui.add_space(8.0);
        }
        for (id, done) in entries {
            let (r, _) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::hover());
            task_row(ui, st, r, id, Place::Day(day), done, day, index, pal, acts);
            rows.push((id, r));
        }
        ui.add_space(8.0);
        let field_id = EId::new("plan_day_field");
        if std::mem::take(&mut ps.focus_field) {
            ui.memory_mut(|m| m.request_focus(field_id));
        }
        let hint = format!("Plan a task for {}\u{2026}", lower_relative(&widgets::friendly_date(day, st.today)));
        if let Some(added) = add_field(ui, st, &mut ps.field, field_id, day, &hint, pal) {
            match added {
                Added::Existing(id) => acts.plan = Some((id, day)),
                Added::New(text) => acts.add = Some((day, text)),
            }
        }
        ui.add_space(12.0);
    });
    drops.day(ui, rect, day, &rows, rect.top() + 4.0);
}

// ---------------------------------------------------------------------------
// The add field: plan an existing task or add a new one
// ---------------------------------------------------------------------------

enum Added {
    Existing(Id),
    New(String),
}

/// Open tasks whose title holds `text`, not yet planned on `day`: unplanned
/// first, then by due date.
fn suggestions(st: &AppState, text: &str, day: NaiveDate) -> Vec<Id> {
    let needle = text.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let open = st.plan.open_days(&st.store);
    let mut found: Vec<&Task> = st
        .store
        .tasks
        .iter()
        .filter(|t| !t.is_done() && open.get(&t.id) != Some(&day) && model::contains_ci(&t.title, &needle))
        .collect();
    found.sort_by_key(|t| {
        let starts = !t.title.to_lowercase().starts_with(&needle);
        (open.contains_key(&t.id), starts, t.due.is_none(), t.due, t.order, t.id)
    });
    found.into_iter().take(MAX_SUGGESTIONS).map(|t| t.id).collect()
}

/// A field that plans an existing task on `day` or adds a new one. While
/// the text matches open tasks they are listed, the first one highlighted,
/// with "New task" last; the arrow keys move the highlight and Enter takes it.
fn add_field(ui: &mut egui::Ui, st: &AppState, field: &mut Field, id: EId, day: NaiveDate, hint: &str, pal: &Palette) -> Option<Added> {
    let mut found = suggestions(st, &field.text, day);
    let focused = ui.memory(|m| m.has_focus(id));
    if focused && !found.is_empty() {
        // found.len() is the "New task" row.
        let last = found.len();
        ui.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                field.pick = Some((field.pick.unwrap_or(0) + 1).min(last));
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                field.pick = Some(field.pick.unwrap_or(0).saturating_sub(1));
            }
        });
    }
    let before = field.text.clone();
    let te = ui.add(egui::TextEdit::singleline(&mut field.text).id(id).hint_text(hint).desired_width(f32::INFINITY));
    if field.text != before {
        field.pick = None;
        found = suggestions(st, &field.text, day);
    }
    let pick = field.pick.unwrap_or(0).min(found.len());
    let text = field.text.trim().to_owned();
    let mut out = None;
    if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !text.is_empty() {
        out = Some(match found.get(pick) {
            Some(id) => Added::Existing(*id),
            None => Added::New(text),
        });
        *field = Field::default();
        te.request_focus(); // keep typing the next one
        return out;
    }
    if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
        *field = Field::default();
    }
    if text.is_empty() {
        return out;
    }
    let list = st.store.list(st.default_list_for_selection()).map(|l| l.name.clone()).unwrap_or_default();
    if found.is_empty() {
        ui.add_space(2.0);
        let hint = format!("Enter adds \u{201c}{}\u{201d} to {list}", widgets::ellipsize(&text, 40));
        ui.label(RichText::new(hint).small().color(pal.muted));
        return out;
    }
    let open = st.plan.open_days(&st.store);
    let width = ui.available_width();
    let text_color = ui.visuals().text_color();
    let row = |ui: &mut egui::Ui, picked: bool, title: String, note: String| {
        let (r, resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
        widgets::paint_item_bg(ui, r, picked, resp.hovered());
        let painter = ui.painter();
        let ng = painter.layout_no_wrap(note, FontId::proportional(12.0), pal.muted);
        let nw = ng.size().x;
        painter.galley(pos2(r.right() - 8.0 - nw, r.center().y - ng.size().y / 2.0), ng, pal.muted);
        let mut job = LayoutJob::single_section(title, TextFormat::simple(FontId::proportional(13.0), text_color));
        job.wrap = TextWrapping::truncate_at_width((r.width() - nw - 28.0).max(20.0));
        let g = painter.layout_job(job);
        painter.galley(pos2(r.left() + 8.0, r.center().y - g.size().y / 2.0), g, text_color);
        resp.clicked()
    };
    for (i, &tid) in found.iter().enumerate() {
        let Some(t) = st.store.task(tid) else { continue };
        let note = match open.get(&tid) {
            Some(d) => format!("moves from {}", lower_relative(&widgets::friendly_date(*d, st.today))),
            None => st.store.list(t.list).map(|l| l.name.clone()).unwrap_or_default(),
        };
        if row(ui, pick == i, t.title.clone(), note) {
            out = Some(Added::Existing(tid));
        }
    }
    let title = format!("+ New task \u{201c}{}\u{201d}", widgets::ellipsize(&text, 60));
    if row(ui, pick == found.len(), title, list) {
        out = Some(Added::New(text));
    }
    ui.add_space(2.0);
    ui.label(RichText::new("\u{2191} \u{2193} to choose, Enter to confirm").small().color(pal.muted));
    if out.is_some() {
        *field = Field::default();
    }
    out
}

/// The add field over a week column or a month cell.
fn add_popup(ctx: &egui::Context, st: &mut AppState, ps: &mut PlanState, pal: &Palette) {
    let Some(mut pop) = ps.popup.take() else { return };
    let mut keep = true;
    let mut added = None;
    let field_id = EId::new("plan_popup_field");
    let area = egui::Area::new(EId::new("plan_popup")).order(Order::Foreground).fixed_pos(pop.pos).constrain(true).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_width(280.0);
            ui.label(RichText::new(format!("Plan for {}", pop.day.format("%A, %b %-d"))).small().color(pal.muted));
            if pop.focus {
                if ui.memory(|m| m.has_focus(field_id)) {
                    pop.focus = false;
                } else {
                    ui.memory_mut(|m| m.request_focus(field_id));
                }
            }
            added = add_field(ui, st, &mut pop.field, field_id, pop.day, "Find a task or type a new one", pal);
            if ui.input(|i| i.key_pressed(Key::Escape)) {
                keep = false;
            }
        });
    });
    if !pop.fresh && area.response.clicked_elsewhere() {
        keep = false;
    }
    match added {
        Some(Added::Existing(id)) => plan_task(st, id, pop.day),
        Some(Added::New(text)) => add_task(st, pop.day, &text),
        None => {}
    }
    if keep {
        pop.fresh = false;
        ps.popup = Some(pop);
    }
}

// ---------------------------------------------------------------------------
// Week board
// ---------------------------------------------------------------------------

/// Seven day columns. Returns the selected column's rect.
#[allow(clippy::too_many_arguments)]
fn week_board(
    ui: &mut egui::Ui,
    st: &mut AppState,
    ps: &PlanState,
    rect: Rect,
    start: NaiveDate,
    index: &HashMap<Id, usize>,
    drops: &mut Drops,
    pal: &Palette,
    acts: &mut Acts,
) -> Option<Rect> {
    const HDR: f32 = 46.0;
    const ADD_H: f32 = 24.0;
    let monday = st.settings.week_starts_monday;
    let col_w = rect.width() / 7.0;
    let text_color = ui.visuals().text_color();
    let hover_fill = ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(0.35);
    let weekend_fill = text_color.gamma_multiply(0.025);
    let base = EId::new("plan_week");
    let painter = ui.painter().clone();
    let mut sel_rect = None;

    for (i, name) in weekday_names(monday).iter().enumerate() {
        let date = add_days(start, i as i64);
        let hr = Rect::from_min_size(pos2(rect.left() + i as f32 * col_w, rect.top()), vec2(col_w, HDR));
        let resp = ui.interact(hr, base.with(("hdr", i)), Sense::click());
        if date == ps.selected {
            sel_rect = Some(hr);
            painter.rect_filled(hr, 0, pal.accent.gamma_multiply(0.10));
        } else if resp.hovered() {
            painter.rect_filled(hr, 0, hover_fill);
        }
        let is_today = date == st.today;
        painter.text(pos2(hr.center().x, hr.top() + 11.0), Align2::CENTER_CENTER, name.to_uppercase(), FontId::proportional(10.5), if is_today { pal.accent } else { pal.muted });
        let num_color = if is_today { widgets::contrast_text(pal.accent) } else { text_color };
        let num = painter.layout_no_wrap(date.day().to_string(), theme::bold(16.0), num_color);
        let c = pos2(hr.center().x, hr.top() + 31.0);
        if is_today {
            painter.circle_filled(c, 12.5, pal.accent);
        }
        painter.galley(c - num.size() * 0.5, num, num_color);
        let resp = resp.on_hover_text(format!("{} (double-click to open the day)", date.format("%A, %B %-d")));
        if resp.double_clicked() {
            acts.open_day = Some(date);
        } else if resp.clicked() {
            acts.select_day = Some(date);
        }
    }

    // Lay out the cards first, so the body knows its height.
    let card_w = col_w - 8.0;
    let mut columns: Vec<Vec<(Id, f32, bool)>> = Vec::with_capacity(7);
    let mut tallest: f32 = 0.0;
    for i in 0..7 {
        let date = add_days(start, i as i64);
        let mut col = Vec::new();
        let mut h = 0.0;
        for e in st.plan.day(date) {
            let Some(t) = task(st, index, e.task) else { continue };
            let g = card_title(ui, t, card_w, false, text_color);
            let ch = g.size().y + 14.0;
            col.push((e.task, ch, plan::is_done(e, t)));
            h += ch + 4.0;
        }
        tallest = tallest.max(h);
        columns.push(col);
    }
    let body = Rect::from_min_max(pos2(rect.left(), rect.top() + HDR), rect.max);
    let content_h = (6.0 + tallest + ADD_H + 12.0).max(body.height());
    // Each column's drop area: (day, whole column, its cards, where a drop on an empty day is marked).
    type Zone = (NaiveDate, Rect, Vec<(Id, Rect)>, f32);
    let mut zones: Vec<Zone> = Vec::with_capacity(7);
    let mut child = ui.new_child(UiBuilder::new().max_rect(body).id_salt("plan_week_body").layout(Layout::top_down(Align::Min)));
    egui::ScrollArea::vertical().id_salt("plan_week_scroll").auto_shrink([false, false]).show(&mut child, |ui| {
        let (crect, _) = ui.allocate_exact_size(vec2(ui.available_width(), content_h), Sense::hover());
        let painter = ui.painter().clone();
        for (i, col) in columns.iter().enumerate() {
            let date = add_days(start, i as i64);
            let cr = Rect::from_min_size(pos2(crect.left() + i as f32 * col_w, crect.top()), vec2(col_w, content_h));
            let resp = ui.interact(cr, base.with(("col", i)), Sense::click());
            if date == ps.selected {
                painter.rect_filled(cr, 0, pal.accent.gamma_multiply(0.06));
            } else if is_weekend(date) {
                painter.rect_filled(cr, 0, weekend_fill);
            }
            let mut y = cr.top() + 6.0;
            let mut rows = Vec::with_capacity(col.len());
            for &(id, h, done) in col {
                let r = Rect::from_min_size(pos2(cr.left() + 4.0, y), vec2(card_w, h));
                card(ui, st, r, id, date, done, index, pal, acts);
                rows.push((id, r));
                y += h + 4.0;
            }
            let ar = Rect::from_min_size(pos2(cr.left() + 4.0, y), vec2(card_w, ADD_H));
            let add = ui.interact(ar, base.with(("add", i)), Sense::click());
            if add.hovered() {
                painter.rect_filled(ar, theme::radius(), hover_fill);
            }
            let c = if add.hovered() { text_color } else { pal.muted };
            painter.text(pos2(ar.left() + 8.0, ar.center().y), Align2::LEFT_CENTER, "+ Add", FontId::proportional(12.0), c);
            if add.on_hover_text(format!("Plan a task for {}", date.format("%a, %b %-d"))).clicked() {
                acts.popup = Some((date, ar.left_bottom()));
            }
            if resp.double_clicked() {
                acts.popup = Some((date, pos2(cr.left() + 4.0, y)));
            } else if resp.clicked() {
                acts.select_day = Some(date);
            }
            // The column's header takes drops too.
            let whole = Rect::from_min_max(pos2(cr.left(), rect.top()), pos2(cr.right(), rect.bottom()));
            zones.push((date, whole, rows, (cr.top() + 4.0).max(body.top() + 2.0)));
        }
    });
    for (date, whole, rows, empty_y) in &zones {
        drops.day(ui, *whole, *date, rows, *empty_y);
    }

    let stroke = Stroke::new(1.0, pal.border);
    for c in 1..7 {
        painter.vline(rect.left() + c as f32 * col_w, rect.y_range(), stroke);
    }
    painter.hline(rect.x_range(), rect.top() + HDR, stroke);
    painter.rect_stroke(rect, theme::radius(), stroke, StrokeKind::Inside);
    sel_rect
}

/// A card's title: up to two lines (one in a month cell).
fn card_title(ui: &egui::Ui, t: &Task, width: f32, done: bool, color: Color32) -> std::sync::Arc<egui::Galley> {
    let mut format = TextFormat::simple(FontId::proportional(12.5), color);
    if done {
        format.strikethrough = Stroke::new(1.0, color);
    }
    let mut job = LayoutJob::single_section(t.title.clone(), format);
    job.wrap = TextWrapping { max_width: (width - 30.0).max(10.0), max_rows: 2, break_anywhere: false, overflow_character: Some('\u{2026}') };
    ui.painter().layout_job(job)
}

/// A planned task as a card in the week board.
#[allow(clippy::too_many_arguments)]
fn card(ui: &mut egui::Ui, st: &mut AppState, r: Rect, id: Id, day: NaiveDate, done: bool, index: &HashMap<Id, usize>, pal: &Palette, acts: &mut Acts) {
    let eid = EId::new(("plan_card", id, day));
    let resp = ui.interact(r, eid, Sense::click_and_drag());
    let ring_c = pos2(r.left() + 13.0, r.top() + 14.0);
    let check = ui.interact(Rect::from_center_size(ring_c, vec2(20.0, 20.0)), eid.with("check"), Sense::click());
    let dragging = resp.dragged();
    {
        let Some(t) = task(st, index, id) else { return };
        let overdue_plan = !done && day < st.today;
        if ui.is_rect_visible(r) {
            let alpha = if dragging { 0.4 } else { 1.0 };
            let painter = ui.painter();
            let fill = if resp.hovered() && !dragging { pal.card_hover } else { pal.card };
            let edge = if st.selected_task == Some(id) { Stroke::new(1.5, pal.accent) } else { Stroke::new(1.0, pal.border) };
            painter.rect(r, 5, fill.gamma_multiply(alpha), edge, StrokeKind::Inside);
            painter.rect_filled(Rect::from_min_size(r.min, vec2(3.0, r.height())), egui::CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 }, widgets::list_color(&st.store, t.list).gamma_multiply(alpha));
            let ring = widgets::priority_color(t.priority, pal).gamma_multiply(alpha);
            paint_check_circle(painter, ring_c, 6.0, ring, done, check.hovered());
            let color = if done { pal.muted } else if overdue_plan { pal.warn } else { ui.visuals().text_color() }.gamma_multiply(alpha);
            let g = card_title(ui, t, r.width(), done, color);
            painter.galley(pos2(r.left() + 24.0, r.top() + 7.0), g, color);
        }
        if dragging {
            let g = card_title(ui, t, 240.0, false, ui.visuals().text_color());
            super::calendar::drag_preview(ui.ctx(), g, widgets::list_color(&st.store, t.list), pal);
        }
    }
    resp.dnd_set_drag_payload(DragPlanned { task: id, day });
    if check.on_hover_text(if done { "Mark not done" } else { "Complete" }).clicked() {
        acts.toggle = Some((id, Place::Day(day)));
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if resp.clicked() {
        acts.open_task = Some(id);
        acts.select_day = Some(day);
    }
    resp.context_menu(|ui| row_menu(ui, st, id, Place::Day(day)));
}

// ---------------------------------------------------------------------------
// Month grid
// ---------------------------------------------------------------------------

/// The 6×7 month grid. Returns the selected cell's rect.
#[allow(clippy::too_many_arguments)]
fn month_grid(
    ui: &mut egui::Ui,
    st: &mut AppState,
    ps: &PlanState,
    rect: Rect,
    start: NaiveDate,
    index: &HashMap<Id, usize>,
    drops: &mut Drops,
    pal: &Palette,
    acts: &mut Acts,
) -> Option<Rect> {
    const HEADER_H: f32 = 22.0;
    let monday = st.settings.week_starts_monday;
    let cell_w = rect.width() / 7.0;
    let cell_h = ((rect.height() - HEADER_H) / 6.0).max(28.0);
    let text_color = ui.visuals().text_color();
    let other_month_fill = ui.visuals().extreme_bg_color.gamma_multiply(0.55);
    let hover_fill = ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(0.35);
    let base = EId::new("plan_month");
    let painter = ui.painter().clone();
    for (i, name) in weekday_names(monday).iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * cell_w, rect.top()), vec2(cell_w, HEADER_H));
        painter.text(r.center(), Align2::CENTER_CENTER, *name, FontId::proportional(11.5), pal.muted);
    }
    let mut sel_rect = None;
    for i in 0..MONTH_DAYS {
        let date = add_days(start, i as i64);
        let (row, col) = (i / 7, i % 7);
        let r = Rect::from_min_size(pos2(rect.left() + col as f32 * cell_w, rect.top() + HEADER_H + row as f32 * cell_h), vec2(cell_w, cell_h));
        let in_month = (date.month(), date.year()) == (ps.anchor.month(), ps.anchor.year());
        let cell = ui.interact(r, base.with(i), Sense::click());
        drops.cell(ui, r, date);
        if !in_month {
            painter.rect_filled(r, 0, other_month_fill);
        }
        if date == ps.selected {
            sel_rect = Some(r);
            painter.rect_filled(r, 0, pal.accent.gamma_multiply(0.10));
        } else if cell.hovered() {
            painter.rect_filled(r, 0, hover_fill);
        }
        let is_today = date == st.today;
        let num_color = if is_today { widgets::contrast_text(pal.accent) } else if in_month { text_color } else { pal.muted.gamma_multiply(0.7) };
        let label = if date.day() == 1 { date.format("%b %-d").to_string() } else { date.day().to_string() };
        let font = if is_today || date.day() == 1 { theme::bold(12.5) } else { FontId::proportional(12.5) };
        let num = painter.layout_no_wrap(label, font, num_color);
        let num_pos = pos2(r.left() + 7.0, r.top() + 4.0);
        if is_today {
            painter.rect_filled(Rect::from_min_size(num_pos, num.size()).expand2(vec2(5.0, 1.5)), 9, pal.accent);
        }
        let num_w = num.size().x;
        painter.galley(num_pos, num, num_color);

        let entries = day_rows(st, index, date);
        let n = entries.len();
        let top = r.top() + 24.0;
        let slots = ((r.bottom() - 3.0 - top + CHIP_GAP) / (CHIP_H + CHIP_GAP)).floor().max(0.0) as usize;
        let shown = if n <= slots { n } else { slots.saturating_sub(1) };
        for (k, &(id, done)) in entries.iter().take(shown).enumerate() {
            let cr = Rect::from_min_size(pos2(r.left() + 3.0, top + k as f32 * (CHIP_H + CHIP_GAP)), vec2(r.width() - 6.0, CHIP_H));
            chip(ui, st, cr, id, date, in_month, done, index, pal, acts);
        }
        if n > shown {
            let more = n - shown;
            if slots > 0 {
                let mr = Rect::from_min_size(pos2(r.left() + 3.0, top + shown as f32 * (CHIP_H + CHIP_GAP)), vec2(r.width() - 6.0, CHIP_H));
                let resp = ui.interact(mr, base.with(("more", i)), Sense::click());
                if resp.hovered() {
                    painter.rect_filled(mr, theme::radius(), hover_fill);
                }
                let c = if resp.hovered() { text_color } else { pal.muted };
                painter.text(pos2(mr.left() + 6.0, mr.center().y), Align2::LEFT_CENTER, format!("+{more} more"), FontId::proportional(11.5), c);
                if resp.on_hover_text("Show the whole day").clicked() {
                    acts.open_day = Some(date);
                }
            } else {
                painter.text(pos2(num_pos.x + num_w + 8.0, num_pos.y + 1.0), Align2::LEFT_TOP, format!("+{more}"), FontId::proportional(11.0), pal.muted);
            }
        }
        if cell.double_clicked() {
            acts.popup = Some((date, r.left_top() + vec2(4.0, 24.0)));
        } else if cell.clicked() {
            acts.select_day = Some(date);
        }
    }
    let grid = Rect::from_min_size(pos2(rect.left(), rect.top() + HEADER_H), vec2(rect.width(), cell_h * 6.0));
    let stroke = Stroke::new(1.0, pal.border);
    for c in 1..7 {
        painter.vline(grid.left() + c as f32 * cell_w, grid.y_range(), stroke);
    }
    for r in 1..6 {
        painter.hline(grid.x_range(), grid.top() + r as f32 * cell_h, stroke);
    }
    painter.rect_stroke(grid, 6, stroke, StrokeKind::Inside);
    if let Some(r) = sel_rect {
        painter.rect_stroke(r.shrink(0.5), 2, Stroke::new(1.5, pal.accent), StrokeKind::Inside);
    }
    sel_rect
}

/// A planned task on one line in a month cell.
#[allow(clippy::too_many_arguments)]
fn chip(ui: &mut egui::Ui, st: &mut AppState, r: Rect, id: Id, day: NaiveDate, in_month: bool, done: bool, index: &HashMap<Id, usize>, pal: &Palette, acts: &mut Acts) {
    let eid = EId::new(("plan_chip", id, day));
    let resp = ui.interact(r, eid, Sense::click_and_drag());
    let ring_c = pos2(r.left() + 8.0, r.center().y);
    let check = ui.interact(Rect::from_center_size(ring_c, vec2(16.0, 16.0)), eid.with("check"), Sense::click());
    let dragging = resp.dragged();
    {
        let Some(t) = task(st, index, id) else { return };
        if ui.is_rect_visible(r) {
            let alpha = if dragging { 0.35 } else if in_month { 1.0 } else { 0.6 };
            let painter = ui.painter();
            if resp.hovered() && !dragging {
                painter.rect_filled(r, theme::radius(), ui.visuals().widgets.hovered.weak_bg_fill);
            }
            paint_check_circle(painter, ring_c, 4.8, widgets::priority_color(t.priority, pal).gamma_multiply(alpha), done, check.hovered());
            let color = if done { pal.muted } else if day < st.today { pal.warn } else { ui.visuals().text_color() }.gamma_multiply(alpha);
            let mut format = TextFormat::simple(FontId::proportional(12.0), color);
            if done {
                format.strikethrough = Stroke::new(1.0, color);
            }
            let mut job = LayoutJob::single_section(t.title.clone(), format);
            job.wrap = TextWrapping::truncate_at_width((r.width() - 20.0).max(10.0));
            let g = painter.layout_job(job);
            painter.galley(pos2(r.left() + 16.0, r.center().y - g.size().y / 2.0), g, color);
        }
        if dragging {
            let g = card_title(ui, t, 240.0, false, ui.visuals().text_color());
            super::calendar::drag_preview(ui.ctx(), g, widgets::list_color(&st.store, t.list), pal);
        }
    }
    resp.dnd_set_drag_payload(DragPlanned { task: id, day });
    if check.on_hover_text(if done { "Mark not done" } else { "Complete" }).clicked() {
        acts.toggle = Some((id, Place::Day(day)));
    }
    let title = task(st, index, id).map(|t| t.title.clone()).unwrap_or_default();
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(title);
    if resp.clicked() {
        acts.open_task = Some(id);
        acts.select_day = Some(day);
    }
    resp.context_menu(|ui| row_menu(ui, st, id, Place::Day(day)));
}

// ---------------------------------------------------------------------------
// The tray: tasks still to plan
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn tray(ui: &mut egui::Ui, st: &mut AppState, ps: &PlanState, rect: Rect, drops: &mut Drops, pal: &Palette, acts: &mut Acts) {
    let open = st.plan.open_days(&st.store);
    let ids: Vec<Id> = st.query_tasks(false).into_iter().filter(|t| !t.is_done() && !open.contains_key(&t.id)).map(|t| t.id).collect();
    let index: HashMap<Id, usize> = st.store.tasks.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("plan_tray").layout(Layout::top_down(Align::Min)));
    let frame = egui::Frame::new().fill(pal.card).stroke(Stroke::new(1.0, pal.border)).corner_radius(theme::card_radius()).inner_margin(egui::Margin::same(10));
    frame.show(&mut child, |ui| {
        ui.set_min_size(rect.size() - vec2(22.0, 22.0));
        ui.set_max_width(rect.width() - 22.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("To plan").font(theme::bold(14.0)));
            ui.label(RichText::new(ids.len().to_string()).small().color(pal.muted));
        });
        let sel = st.selection_title();
        let day = widgets::friendly_date(ps.selected, st.today);
        ui.label(RichText::new(format!("Open tasks in {sel}. Drag one onto a day, or + plans it for {}.", lower_relative(&day))).small().color(pal.muted));
        ui.add_space(4.0);
        egui::ScrollArea::vertical().id_salt("plan_tray_rows").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let width = ui.available_width();
            if ids.is_empty() {
                ui.add_space(6.0);
                let text = if st.filter.trim().is_empty() {
                    format!("Nothing left to plan in {sel}.")
                } else {
                    "No open tasks match the filter.".to_owned()
                };
                ui.label(RichText::new(text).color(pal.muted));
                ui.label(RichText::new("Pick another list in the sidebar to plan its tasks.").small().color(pal.muted));
            }
            for id in ids {
                let (r, _) = ui.allocate_exact_size(vec2(width, TRAY_ROW_H), Sense::hover());
                // The tray lists open tasks only.
                task_row(ui, st, r, id, Place::Tray, false, ps.selected, &index, pal, acts);
            }
        });
    });
    drops.tray(ui, rect);
}

// ---------------------------------------------------------------------------
// Applying what the frame asked for
// ---------------------------------------------------------------------------

fn apply(st: &mut AppState, ps: &mut PlanState, span: Span, monday: bool, acts: Acts) {
    if let Some(s) = acts.span {
        set_span(st, ps, s);
        // A newly shown period draws on the next frame.
        ps.focus_field = false;
    }
    if let Some(d) = acts.select_day {
        ps.select(span, d, monday);
    }
    if let Some(d) = acts.open_day {
        set_span(st, ps, Span::Day);
        ps.selected = d;
        ps.anchor = d;
    }
    if let Some((id, place)) = acts.toggle {
        toggle(st, id, place);
    }
    if let Some(id) = acts.open_task {
        if st.store.task(id).is_some() {
            st.select_task(id);
        }
    }
    if let Some((id, day)) = acts.plan {
        plan_task(st, id, day);
        ps.select(span, day, monday);
    }
    if let Some((day, text)) = acts.add {
        add_task(st, day, &text);
    }
    if let Some((dragged, to, before)) = acts.drop {
        dropped(st, dragged, to, before);
        if let Some(day) = to {
            ps.select(span, day, monday);
        }
    }
    if let Some((id, from)) = acts.carry {
        if let Some(t) = st.store.task(id) {
            st.plan.move_entry(t, from, st.today, None);
        }
    }
    if acts.carry_all {
        let n = st.plan.carry_to(st.today, &st.store);
        if n > 0 {
            st.toast_ok(format!("Moved {n} task{} to today", if n == 1 { "" } else { "s" }));
        }
    }
    if let Some((day, pos)) = acts.popup {
        ps.select(span, day, monday);
        ps.popup = Some(Popup { day, pos, field: Field::default(), fresh: true, focus: true });
    }
}

/// The checkbox of a row: a planned repeating task that was done on its day
/// becomes open there again; anything else is completed or reopened.
fn toggle(st: &mut AppState, id: Id, place: Place) {
    let Some(t) = st.store.task(id) else { return };
    if let Place::Day(day) = place {
        if !t.is_done() && st.plan.day(day).iter().any(|e| e.task == id && plan::is_record(e, t)) {
            let t = t.clone();
            st.plan.reopen(&t, day);
            return;
        }
    }
    toggle_done_with_toast(st, id);
}

/// Plan an existing task on `day`.
fn plan_task(st: &mut AppState, id: Id, day: NaiveDate) {
    plan_at(st, id, day, None);
}

/// Plan `id` on `day`, saying why not when it was done there already (a
/// repeating task's record keeps that day).
fn plan_at(st: &mut AppState, id: Id, day: NaiveDate, before: Option<Id>) {
    let Some(t) = st.store.task(id).cloned() else { return };
    if st.plan.done_on(&t, day) {
        let when = lower_relative(&widgets::friendly_date(day, st.today));
        st.toast(format!("\u{201c}{}\u{201d} was already done {}. Plan its next time on another day.", widgets::ellipsize(&t.title, 40), on_day(&when)));
        return;
    }
    st.plan.plan(&t, day, before);
}

/// "today", "on Dec 14": a friendly date after a verb.
fn on_day(when: &str) -> String {
    if ["today", "tomorrow", "yesterday"].contains(&when) { when.to_owned() } else { format!("on {when}") }
}

/// Add a new task in the selection's list (with its tag or star, as the
/// other views do) and plan it on `day`.
fn add_task(st: &mut AppState, day: NaiveDate, text: &str) {
    let title = text.trim();
    if title.is_empty() {
        return;
    }
    let list = st.default_list_for_selection();
    let id = st.store.add_task(list, title);
    let tag = match &st.selection {
        Selection::Tag(tag) => Some(tag.clone()),
        _ => None,
    };
    let important = st.selection == Selection::Smart(Smart::Important);
    if let Some(t) = st.store.task_mut(id) {
        if let Some(tag) = tag {
            t.tags.push(tag);
        }
        t.important |= important;
    }
    plan_task(st, id, day);
    let list = st.store.list(list).map(|l| l.name.clone()).unwrap_or_default();
    st.toast_ok(format!("Added \u{201c}{}\u{201d} to {list}", widgets::ellipsize(title, 40)));
}

/// A drop: onto a day plans or moves the task there, onto the tray takes it
/// off the day it came from.
fn dropped(st: &mut AppState, dragged: Dragged, to: Option<NaiveDate>, before: Option<Id>) {
    let Some(t) = st.store.task(dragged.task()).cloned() else { return };
    match (dragged, to) {
        (Dragged::Task(id), Some(day)) => plan_at(st, id, day, before),
        (Dragged::Planned(p), Some(day)) => {
            if !st.plan.move_entry(&t, p.day, day, before) && p.day != day && st.plan.day(day).iter().any(|e| e.task == t.id) {
                // A repeating task's record and its next time.
                let when = lower_relative(&widgets::friendly_date(day, st.today));
                st.toast(format!("\u{201c}{}\u{201d} is planned {} already.", widgets::ellipsize(&t.title, 40), on_day(&when)));
            }
        }
        (Dragged::Planned(p), None) => {
            st.plan.unplan(p.task, p.day);
        }
        (Dragged::Task(_), None) => {}
    }
}

/// The Plan items of every task's right-click menu: plan it for a day, or
/// take it off the plan.
pub fn plan_menu(ui: &mut egui::Ui, st: &mut AppState, id: Id) {
    let Some(t) = st.store.task(id).cloned() else { return };
    let today = st.today;
    let planned = st.plan.open_day(&t);
    ui.menu_button("Plan", |ui| {
        for (label, day) in [("Today", today), ("Tomorrow", add_days(today, 1))] {
            if ui.add_enabled(planned != Some(day) && !st.plan.done_on(&t, day), egui::Button::new(label)).clicked() {
                st.plan.plan(&t, day, None);
                ui.close();
            }
        }
        let mut pick = planned;
        if widgets::date_picker_labeled(ui, ("plan_pick", id), "Pick a day", &mut pick, today, st.settings.week_starts_monday) {
            match pick {
                Some(day) => plan_task(st, id, day),
                None => {
                    st.plan.unplan_task(&t);
                }
            }
            ui.close();
        }
        if planned.is_some() {
            ui.separator();
            if ui.button("Take off the plan").clicked() {
                st.plan.unplan_task(&t);
                ui.close();
            }
        }
    });
}

#[cfg(test)]
mod tests;

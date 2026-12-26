//! Day and Week time grids of the Calendar section.
//!
//! Events are tinted blocks from their start to their end; tasks due at a
//! time are slim outlined rows with a completion ring; all-day events (solid) and tasks without a time sit in the strip
//! above the hours. Overlapping items share their column side by side.
//!
//! * Drag on empty space to create an event for that span; double-click for
//!   one of the default length.
//! * Drag an event to move it (to another time or day), or its bottom edge to
//!   change its end. Drag a task to give it a new due time, or into the
//!   all-day strip to drop the time.
//! * Everything snaps to 15 minutes.
//!
//! Like the month grid, only what is on screen is gathered, once per frame.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use eframe::egui::{
    self, text::LayoutJob, text::TextWrapping, Align2, Color32, CursorIcon, FontId, Rect, Sense,
    Stroke, StrokeKind, TextFormat, UiBuilder,
};

use super::editor::NewAt;
use super::layout::{self, INSET, WEEK_HEADER as HDR};
use super::{add_days, event_at, event_look, fade, is_weekend, task_at, weekday_names, Acts, CalState, DragEvent, Entry};
use crate::events::{self, snap};
use crate::model::Id;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::views::{self, DragTask};
use crate::widgets;

const GUTTER: f32 = 56.0;
const STRIP_ROW: f32 = 22.0;
const STRIP_GAP: f32 = 2.0;
const STRIP_PAD: f32 = 6.0;
const STRIP_MAX_ROWS: usize = 3;
/// Minutes every move and new event snaps to.
const SNAP_MIN: u32 = 15;
/// Shortest drawn block (points), so a five-minute event stays clickable.
const MIN_BLOCK_H: f32 = 24.0;
/// Minutes a timed task takes up when laying out overlaps.
const TASK_SPAN_MIN: i64 = 30;
const SCROLL_ID: &str = "magnetite.timegrid.scroll";
const SCROLLED_ID: &str = "magnetite.timegrid.scrolled";
const CREATE_ID: &str = "magnetite.timegrid.create";

#[derive(Clone, Copy, Debug)]
enum Kind {
    Event { idx: usize, id: Id, at: NaiveDateTime, read_only: bool },
    Task { idx: usize, id: Id, done: bool },
}

/// Part of an item inside one day column, in minutes from that midnight.
#[derive(Clone, Copy, Debug)]
struct Seg {
    kind: Kind,
    day: usize,
    top: i64,
    bottom: i64,
    /// The item ends inside this segment (its end can be dragged here).
    ends_here: bool,
    col: usize,
    cols: usize,
}

/// Something in the all-day strip of one day.
#[derive(Clone, Copy, Debug)]
enum StripItem {
    Event(Entry),
    Task { idx: usize, id: Id },
}

struct Layout {
    segs: Vec<Seg>,
    strip: Vec<Vec<StripItem>>,
}

fn gather(st: &AppState, start: NaiveDate, days: usize, hour_h: f32) -> Layout {
    // A short block is drawn at least MIN_BLOCK_H tall: lay it out that tall.
    let min_len = (MIN_BLOCK_H / hour_h.max(1.0) * 60.0).ceil() as i64;
    let mut segs = Vec::new();
    let mut strip: Vec<Vec<StripItem>> = vec![Vec::new(); days];
    let end = add_days(start, days as i64);
    for o in super::visible_occurrences(st, start, days) {
        let read_only = st.events.is_read_only(o.calendar);
        // All-day events, and anything a day or longer, go in the strip.
        if o.all_day || o.end - o.start >= Duration::hours(24) {
            let mut d = o.start.date().max(start);
            while d <= o.last_day() && d < end {
                let time = None;
                let e = Entry { day: 0, idx: o.idx, id: o.id, ghost: false, done: false, time, prio: 0, order: 0, event: Some(o.start) };
                strip[(d - start).num_days() as usize].push(StripItem::Event(e));
                d = add_days(d, 1);
            }
            continue;
        }
        let kind = Kind::Event { idx: o.idx, id: o.id, at: o.start, read_only };
        let mut d = o.start.date().max(start);
        while d < end {
            let midnight = d.and_time(NaiveTime::MIN);
            if o.end <= midnight && o.end > o.start {
                break;
            }
            let top = (o.start - midnight).num_minutes().max(0);
            let bottom = (o.end - midnight).num_minutes().min(24 * 60);
            segs.push(Seg { kind, day: (d - start).num_days() as usize, top, bottom: bottom.max(top), ends_here: o.end <= midnight + Duration::days(1), col: 0, cols: 1 });
            if o.end <= midnight + Duration::days(1) {
                break;
            }
            d = add_days(d, 1);
        }
    }
    if super::planner_shows_tasks(st) {
        for (idx, t) in st.store.tasks.iter().enumerate() {
            let Some(due) = t.due.filter(|d| *d >= start && *d < end) else { continue };
            let day = (due - start).num_days() as usize;
            match t.due_time {
                None => strip[day].push(StripItem::Task { idx, id: t.id }),
                Some(time) => {
                    let top = i64::from(time.num_seconds_from_midnight() / 60);
                    let kind = Kind::Task { idx, id: t.id, done: t.is_done() };
                    segs.push(Seg { kind, day, top, bottom: (top + TASK_SPAN_MIN).min(24 * 60), ends_here: false, col: 0, cols: 1 });
                }
            }
        }
    }
    // All-day events before tasks; then by title for a stable order.
    for items in &mut strip {
        items.sort_by_key(|i| matches!(i, StripItem::Task { .. }));
    }
    for day in 0..days {
        let mut idxs: Vec<usize> = segs.iter().enumerate().filter(|(_, s)| s.day == day).map(|(i, _)| i).collect();
        idxs.sort_by_key(|&i| (segs[i].top, -segs[i].bottom));
        assign_columns(&mut segs, &idxs, min_len);
    }
    Layout { segs, strip }
}

/// Side-by-side columns for overlapping segments of one day (`order` is
/// sorted by start). Each cluster of overlapping segments shares its width.
/// `min_len` is how many minutes the shortest drawn block covers.
fn assign_columns(segs: &mut [Seg], order: &[usize], min_len: i64) {
    let mut cluster: Vec<usize> = Vec::new();
    let mut cols_end: Vec<i64> = Vec::new();
    let mut cluster_end = i64::MIN;
    let flush = |segs: &mut [Seg], cluster: &mut Vec<usize>, cols_end: &mut Vec<i64>| {
        let n = cols_end.len().max(1);
        for &i in cluster.iter() {
            segs[i].cols = n;
        }
        cluster.clear();
        cols_end.clear();
    };
    for &i in order {
        // A short item still takes up room on screen.
        let (top, bottom) = (segs[i].top, segs[i].bottom.max(segs[i].top + min_len));
        if top >= cluster_end && !cluster.is_empty() {
            flush(segs, &mut cluster, &mut cols_end);
        }
        let col = match cols_end.iter().position(|&e| e <= top) {
            Some(c) => {
                cols_end[c] = bottom;
                c
            }
            None => {
                cols_end.push(bottom);
                cols_end.len() - 1
            }
        };
        segs[i].col = col;
        cluster.push(i);
        cluster_end = if cluster.len() == 1 { bottom } else { cluster_end.max(bottom) };
    }
    flush(segs, &mut cluster, &mut cols_end);
}

/// Geometry of the grid for this frame.
#[derive(Clone, Copy)]
struct Geo {
    start: NaiveDate,
    days: usize,
    left: f32,
    col_w: f32,
    top: f32,
    hour_h: f32,
}

impl Geo {
    fn col_rect(&self, day: usize, top: f32, height: f32) -> Rect {
        Rect::from_min_size(egui::pos2(self.left + day as f32 * self.col_w, top), egui::vec2(self.col_w, height))
    }
    fn y(&self, minutes: i64) -> f32 {
        self.top + minutes as f32 / 60.0 * self.hour_h
    }
    /// The moment under `y` on `day`, snapped, kept inside the day.
    fn time_at(&self, day: usize, y: f32, latest_min: i64) -> NaiveDateTime {
        let minutes = (((y - self.top) / self.hour_h) * 60.0).round() as i64;
        let midnight = add_days(self.start, day as i64).and_time(NaiveTime::MIN);
        let t = snap(midnight + Duration::minutes(minutes.clamp(0, latest_min)), SNAP_MIN);
        t.min(midnight + Duration::minutes(latest_min))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn show(ui: &mut egui::Ui, st: &mut AppState, cs: &CalState, rect: Rect, start: NaiveDate, days: usize, pal: &Palette, acts: &mut Acts) {
    let days = days.clamp(1, 7);
    let layout = gather(st, start, days, st.settings.calendar_hour_height);
    let hour_h = st.settings.calendar_hour_height;
    let col_w = ((rect.width() - GUTTER) / days as f32).max(24.0);
    let left = rect.left() + GUTTER;
    let text = ui.visuals().text_color();
    let painter = ui.painter_at(rect);

    // ----- header -----
    let names = weekday_names(true);
    for day in 0..days {
        let date = add_days(start, day as i64);
        let hr = Rect::from_min_size(egui::pos2(left + day as f32 * col_w, rect.top()), egui::vec2(col_w, HDR));
        let resp = ui.interact(hr, crate::split::id(("magnetite.tg.hdr", day)), Sense::click());
        if date == cs.selected && days > 1 {
            painter.rect_filled(hr, 0, pal.accent.gamma_multiply(0.08));
        } else if resp.hovered() {
            painter.rect_filled(hr, 0, ui.visuals().widgets.hovered.weak_bg_fill.gamma_multiply(0.5));
        }
        let name = names[date.weekday().num_days_from_monday() as usize];
        layout::weekday(ui, hr, name, date, st.today, pal);
        let tip = if days > 1 { format!("{}. Double-click to show this day.", date.format("%A, %B %-d, %Y")) } else { date.format("%A, %B %-d, %Y").to_string() };
        let resp = resp.on_hover_text(tip);
        if resp.double_clicked() && days > 1 {
            acts.open_day = Some(date);
        } else if resp.clicked() {
            acts.select_day = Some(date);
        }
    }

    // ----- all-day strip -----
    // Week overflow opens the day. In Day view the all-day rows scroll independently.
    let limit = if days == 1 { 3 * STRIP_MAX_ROWS } else { STRIP_MAX_ROWS };
    let max_rows = strip_capacity(rect.height()).min(limit + 1);
    let rows = layout.strip.iter().map(Vec::len).max().unwrap_or(0).clamp(1, max_rows);
    let strip_h = 2.0 * STRIP_PAD + rows as f32 * (STRIP_ROW + STRIP_GAP) - STRIP_GAP;
    let strip = Rect::from_min_size(egui::pos2(rect.left(), rect.top() + HDR), egui::vec2(rect.width(), strip_h));
    let label = egui::pos2(left - 12.0, strip.top() + STRIP_PAD + STRIP_ROW / 2.0);
    painter.text(label, Align2::RIGHT_CENTER, "All day", FontId::proportional(11.0), pal.muted);
    let mut strip_drop: Option<usize> = None;
    for (day, items) in layout.strip.iter().enumerate() {
        let date = add_days(start, day as i64);
        let cell = Rect::from_min_size(egui::pos2(left + day as f32 * col_w, strip.top()), egui::vec2(col_w, strip_h));
        let resp = ui.interact(cell, crate::split::id(("magnetite.tg.strip", day)), Sense::click());
        if strip_target(&resp, date, st, acts) {
            strip_drop = Some(day);
        }
        if resp.double_clicked() {
            acts.new_event = Some(NewAt::all_day(date, cell.left_bottom()));
        } else if resp.clicked() {
            acts.select_day = Some(date);
        }
        if date == cs.selected && days > 1 {
            painter.rect_filled(cell, 0, pal.accent.gamma_multiply(0.05));
        }
        let inner = cell.shrink2(egui::vec2(INSET, STRIP_PAD));
        let mut draw = |ui: &mut egui::Ui, item: &StripItem, r: Rect| match *item {
            StripItem::Event(e) => super::event_chip(ui, st, &e, r, date, false, pal, acts),
            StripItem::Task { idx, id } => super::chip(ui, st, (idx, id, false), r, Some(date), false, pal, acts),
        };
        if days == 1 && items.len() > max_rows {
            let mut child = ui.new_child(UiBuilder::new().max_rect(inner).id_salt("magnetite.tg.all_day"));
            child.shrink_clip_rect(inner);
            child.spacing_mut().item_spacing.y = STRIP_GAP;
            egui::ScrollArea::vertical().id_salt(date).min_scrolled_height(0.0).auto_shrink([false, false])
                .show_rows(&mut child, STRIP_ROW, items.len(), |ui, range| {
                    for i in range {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), STRIP_ROW), Sense::hover());
                        draw(ui, &items[i], r);
                    }
                });
            continue;
        }
        let shown = if items.len() > max_rows { max_rows - 1 } else { items.len() };
        let row = |k: usize| {
            let at = inner.min + egui::vec2(0.0, k as f32 * (STRIP_ROW + STRIP_GAP));
            Rect::from_min_size(at, egui::vec2(inner.width(), STRIP_ROW))
        };
        for (k, item) in items.iter().take(shown).enumerate() {
            draw(ui, item, row(k));
        }
        if items.len() > shown {
            let r = row(shown);
            let more = ui.interact(r, crate::split::id(("magnetite.tg.more", day)), Sense::click());
            let c = if more.hovered() { text } else { pal.muted };
            layout::more_label(&painter, r, items.len() - shown, c);
            // The hidden items, by name; in a Week view a click shows the day.
            let more = more.on_hover_ui(|ui| {
                for title in items[shown..].iter().take(20).filter_map(|i| strip_title(st, i)) {
                    ui.label(title);
                }
            });
            if more.clicked() {
                acts.open_day = Some(date);
            }
        }
    }

    // ----- hours -----
    let body = Rect::from_min_max(egui::pos2(rect.left(), strip.bottom().min(rect.bottom())), rect.max);
    let content_h = 24.0 * hour_h + MIN_BLOCK_H;
    let ctx = ui.ctx().clone();
    let scrolled = ctx.data(|d| d.get_temp::<(f32, u8)>(crate::split::id(SCROLLED_ID)));
    let want = (hour_h, st.settings.calendar_day_start);
    let mut child = ui.new_child(UiBuilder::new().max_rect(body).id_salt("magnetite.tg.body"));
    child.shrink_clip_rect(body);
    let mut area = egui::ScrollArea::vertical().id_salt(SCROLL_ID).min_scrolled_height(0.0).auto_shrink([false, false]);
    if scrolled != Some(want) {
        // A little above the hour, so its label shows in full.
        area = area.vertical_scroll_offset((f32::from(want.1) * hour_h - 12.0).max(0.0));
        ctx.data_mut(|d| d.insert_temp(crate::split::id(SCROLLED_ID), want));
    }
    area.show(&mut child, |ui| {
        let (content, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), content_h), Sense::hover());
        let geo = Geo { start, days, left, col_w, top: content.top(), hour_h };
        grid(ui, st, cs, &geo, content, &layout, pal, acts);
    });

    // Frame and separators over everything.
    let stroke = theme::divider(pal.border);
    for day in 0..days {
        painter.vline(left + day as f32 * col_w, rect.y_range(), stroke);
    }
    painter.rect_stroke(rect, theme::radius(), Stroke::new(1.0, pal.border), StrokeKind::Inside);
    painter.hline(rect.x_range(), strip.top(), stroke);
    painter.hline(rect.x_range(), strip.bottom(), stroke);
    if let Some(day) = strip_drop {
        let r = Rect::from_min_size(egui::pos2(left + day as f32 * col_w, strip.top()), egui::vec2(col_w, strip_h));
        painter.rect_stroke(r.shrink(1.0), theme::radius(), Stroke::new(2.0, pal.accent), StrokeKind::Inside);
    }
}

/// Leave space for scrolling the hours even in a short window. Overflow
/// shares the last row instead of pushing the time grid off the screen.
fn strip_capacity(height: f32) -> usize {
    let room = height - HDR - 80.0 - 2.0 * STRIP_PAD + STRIP_GAP;
    (room / (STRIP_ROW + STRIP_GAP)).floor().max(1.0) as usize
}

/// Title of an all-day strip item, for the "+N more" list.
fn strip_title(st: &AppState, item: &StripItem) -> Option<String> {
    match *item {
        StripItem::Event(e) => event_at(st, e.idx, e.id).map(|ev| ev.title.clone()),
        StripItem::Task { idx, id } => task_at(st, idx, id).map(|t| format!("Due: {}", t.title)),
    }
}

/// Drops onto a day of the all-day strip: tasks lose their time, events
/// become all-day (or move, when they already are).
fn strip_target(resp: &egui::Response, date: NaiveDate, st: &AppState, acts: &mut Acts) -> bool {
    if let Some(p) = super::released::<DragTask>(resp) {
        acts.set_due = Some((p.0, date, None));
    }
    if let Some(p) = super::released::<DragEvent>(resp) {
        let all_day = st.events.event(p.id).is_some_and(|e| e.all_day);
        let day_offset = Duration::days(p.grab_min.div_euclid(24 * 60));
        if all_day {
            acts.move_event = Some((p.id, p.at, date.and_time(p.at.time()) - day_offset));
        } else {
            acts.retime_event = Some((p.id, p.at, date.and_time(NaiveTime::MIN), true));
        }
    }
    resp.dnd_hover_payload::<DragTask>().is_some() || resp.dnd_hover_payload::<DragEvent>().is_some()
}

#[allow(clippy::too_many_arguments)]
fn grid(ui: &mut egui::Ui, st: &mut AppState, cs: &CalState, geo: &Geo, content: Rect, layout: &Layout, pal: &Palette, acts: &mut Acts) {
    let painter = ui.painter().clone();
    let text = ui.visuals().text_color();
    let line = theme::divider(pal.border);
    let faint = Stroke::new(1.0, pal.border.gamma_multiply(0.32));
    let weekend = text.gamma_multiply(0.025);

    // Background, hour lines and labels.
    for day in 0..geo.days {
        let date = add_days(geo.start, day as i64);
        let col = geo.col_rect(day, content.top(), content.height());
        if date == cs.selected && geo.days > 1 {
            painter.rect_filled(col, 0, pal.accent.gamma_multiply(0.05));
        } else if is_weekend(date) {
            painter.rect_filled(col, 0, weekend);
        }
    }
    for h in 0..24 {
        if geo.y((h + 1) * 60) < ui.clip_rect().top() || geo.y(h * 60) > ui.clip_rect().bottom() + 8.0 {
            continue;
        }
        let y = geo.y(h * 60);
        if h > 0 {
            painter.hline(geo.left..=content.right(), y, line);
            let label = widgets::friendly_time(NaiveTime::from_hms_opt(h as u32, 0, 0).unwrap_or(NaiveTime::MIN));
            painter.text(egui::pos2(geo.left - 12.0, y), Align2::RIGHT_CENTER, label, FontId::proportional(11.0), pal.muted);
        }
        if geo.hour_h >= 40.0 {
            painter.hline(geo.left..=content.right(), geo.y(h * 60 + 30), faint);
        }
    }

    // Empty space: create by dragging, drop to move.
    let create_id = crate::split::id(CREATE_ID);
    let latest = 24 * 60 - i64::from(SNAP_MIN);
    let mut hover_drop: Option<(usize, NaiveDateTime, i64)> = None;
    for day in 0..geo.days {
        let date = add_days(geo.start, day as i64);
        let col = geo.col_rect(day, content.top(), content.height());
        let resp = ui.interact(col, crate::split::id(("magnetite.tg.col", day)), Sense::click_and_drag());
        let pointer = ui.ctx().pointer_interact_pos();
        if let (Some(p), Some(pos)) = (super::released::<DragEvent>(&resp), pointer) {
            // Keep the spot where the block was grabbed under the pointer.
            // The grabbed spot (a later day of a long event included) lands under the pointer.
            let to = snap(geo.time_at(day, pos.y, latest) - Duration::minutes(p.grab_min), SNAP_MIN);
            if st.events.event(p.id).is_some_and(|e| e.all_day) {
                acts.retime_event = Some((p.id, p.at, geo.time_at(day, pos.y, latest), false));
            } else {
                acts.move_event = Some((p.id, p.at, to));
            }
        }
        if let (Some(p), Some(pos)) = (super::released::<DragTask>(&resp), pointer) {
            let t = geo.time_at(day, pos.y, latest);
            acts.set_due = Some((p.0, t.date(), Some(t.time())));
        }
        if let Some(pos) = pointer.filter(|_| resp.contains_pointer()) {
            if let Some(p) = resp.dnd_hover_payload::<DragEvent>() {
                let len = st.events.event(p.id).map_or(60, |e| if e.all_day { i64::from(st.settings.calendar_event_minutes) } else { e.duration().num_minutes() });
                let grab = if st.events.event(p.id).is_some_and(|e| e.all_day) { 0 } else { p.grab_min };
                hover_drop = Some((day, geo.time_at(day, pos.y, latest) - Duration::minutes(grab), len.max(15)));
            } else if resp.dnd_hover_payload::<DragTask>().is_some() {
                hover_drop = Some((day, geo.time_at(day, pos.y, latest), 0));
            }
        }
        // Drag out a new event.
        if resp.drag_started() {
            if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
                let from = geo.time_at(day, origin.y, latest);
                ui.ctx().data_mut(|d| d.insert_temp(create_id, (day, from)));
            }
        }
        if resp.double_clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let s = geo.time_at(day, pos.y, latest);
                let e = s + Duration::minutes(i64::from(st.settings.calendar_event_minutes));
                acts.new_event = Some(NewAt::timed(s, e, egui::pos2(col.right() + 4.0, pos.y - 20.0)));
            }
        } else if resp.clicked() {
            acts.select_day = Some(date);
        }
    }
    if let Some((day, from)) = ui.ctx().data(|d| d.get_temp::<(usize, NaiveDateTime)>(create_id)) {
        let still = ui.input(|i| i.pointer.primary_down());
        if let Some(pos) = ui.ctx().pointer_interact_pos() {
            let to = geo.time_at(day, pos.y, 24 * 60);
            let (a, b) = if to >= from { (from, to) } else { (to, from) };
            let b = b.max(a + Duration::minutes(i64::from(SNAP_MIN)));
            let r = span_rect(geo, day, a, b);
            painter.rect(r.shrink2(egui::vec2(INSET, 1.0)), theme::radius(), pal.accent.gamma_multiply(0.30), Stroke::new(1.5, pal.accent), StrokeKind::Inside);
            painter.text(r.left_top() + egui::vec2(8.0, 4.0), Align2::LEFT_TOP, events::time_range(a, b, false), FontId::proportional(11.5), text);
            if !still {
                ui.ctx().data_mut(|d| d.remove::<(usize, NaiveDateTime)>(create_id));
                acts.new_event = Some(NewAt::timed(a, b, egui::pos2(r.right() + 4.0, r.top())));
            }
        } else if !still {
            ui.ctx().data_mut(|d| d.remove::<(usize, NaiveDateTime)>(create_id));
        }
    }

    // Items.
    for seg in &layout.segs {
        match seg.kind {
            Kind::Event { idx, id, at, read_only } => event_block(ui, st, geo, seg, (idx, id, at, read_only), acts),
            Kind::Task { idx, id, done } => task_marker(ui, st, geo, seg, (idx, id, done), pal, acts),
        }
    }

    // Where a dragged item would land.
    if let Some((day, at, len)) = hover_drop {
        if len > 0 {
            let r = span_rect(geo, day, at, at + Duration::minutes(len));
            painter.rect(r.shrink2(egui::vec2(INSET, 1.0)), theme::radius(), pal.accent.gamma_multiply(0.18), Stroke::new(1.5, pal.accent), StrokeKind::Inside);
            painter.text(r.left_top() + egui::vec2(8.0, 3.0), Align2::LEFT_TOP, widgets::friendly_time(at.time()), FontId::proportional(11.0), text);
        } else {
            let y = geo.y(i64::from(at.time().num_seconds_from_midnight() / 60));
            let c = geo.col_rect(day, y, 0.0);
            painter.hline(c.x_range(), y, Stroke::new(2.0, pal.accent));
            painter.text(egui::pos2(c.left() + 6.0, y - 2.0), Align2::LEFT_BOTTOM, widgets::friendly_time(at.time()), FontId::proportional(11.0), pal.accent);
        }
    }

    // The current time.
    if let Some(day) = (0..geo.days).find(|&d| add_days(geo.start, d as i64) == st.today) {
        let y = geo.y(i64::from(st.now.time().num_seconds_from_midnight() / 60));
        let c = geo.col_rect(day, y, 0.0);
        painter.hline(c.x_range(), y, Stroke::new(1.5, pal.danger));
        painter.circle_filled(egui::pos2(c.left(), y), 4.0, pal.danger);
    }
}

/// Rectangle of a span on one day (clipped to the day).
fn span_rect(geo: &Geo, day: usize, a: NaiveDateTime, b: NaiveDateTime) -> Rect {
    let midnight = add_days(geo.start, day as i64).and_time(NaiveTime::MIN);
    let top = (a - midnight).num_minutes().clamp(0, 24 * 60);
    let bottom = (b - midnight).num_minutes().clamp(top, 24 * 60);
    let (y0, y1) = (geo.y(top), geo.y(bottom).max(geo.y(top) + MIN_BLOCK_H));
    geo.col_rect(day, y0, y1 - y0)
}

fn seg_rect(geo: &Geo, seg: &Seg, min_h: f32) -> Rect {
    let col = geo.col_rect(seg.day, 0.0, 0.0);
    // Equal outer insets and gaps even when many events overlap.
    let gap = INSET.min(geo.col_w / (seg.cols as f32 * 3.0));
    let w = (geo.col_w - gap) / seg.cols as f32;
    let x = col.left() + gap + seg.col as f32 * w;
    let y0 = geo.y(seg.top);
    let y1 = geo.y(seg.bottom).max(y0 + min_h);
    Rect::from_min_max(egui::pos2(x, y0 + 1.0), egui::pos2(x + w - gap, y1 - 1.0))
}

fn event_block(ui: &mut egui::Ui, st: &mut AppState, geo: &Geo, seg: &Seg, (idx, id, at, read_only): (usize, Id, NaiveDateTime, bool), acts: &mut Acts) {
    let r = seg_rect(geo, seg, MIN_BLOCK_H);
    let eid = crate::split::id(("magnetite.tg.event", id, at, seg.day));
    let resp = ui.interact(r, eid, if read_only { Sense::click() } else { Sense::click_and_drag() });
    let handle = (!read_only && seg.ends_here && r.height() >= 22.0).then(|| {
        let hr = Rect::from_min_max(egui::pos2(r.left(), r.bottom() - 5.0), r.right_bottom());
        ui.interact(hr, eid.with("end"), Sense::drag()).on_hover_cursor(CursorIcon::ResizeVertical)
    });
    let selected = st.selected_event.is_some_and(|s| s.id == id && s.at.is_none_or(|a| a == at));
    let resizing = handle.as_ref().is_some_and(|h| h.dragged());
    {
        let Some(ev) = event_at(st, idx, id) else { return };
        let color = super::calendar_color(st, ev.calendar);
        let alpha = if resp.dragged() || resizing { 0.4 } else { 1.0 };
        let lk = event_look(ui, color, false, alpha);
        let p = ui.painter();
        let fill = if resp.hovered() && !resp.dragged() { lk.fill.gamma_multiply(1.3) } else { lk.fill };
        p.rect_filled(r, theme::radius(), fill);
        if r.width() < 40.0 {
            if ui.is_rect_visible(r) {
                layout::event_initial(p, r, &ev.title, lk.text);
            }
        } else {
            layout::accent_stripe(p, r, lk.edge);
        }
        if selected {
            p.rect_stroke(r, theme::radius(), Stroke::new(1.5, ui.visuals().strong_text_color()), StrokeKind::Inside);
        }
        // Title, then time and place as far as the block allows.
        let inner = r.shrink2(egui::vec2(6.0, 4.0));
        let inner = Rect::from_min_max(inner.min + egui::vec2(3.0, 0.0), inner.max);
        if r.width() >= 40.0 && ui.is_rect_visible(r) {
            block_text(p, inner, r, &ev.title, at, ev.duration(), &ev.location, &lk);
        }
        if let Some(h) = handle.as_ref().filter(|h| h.dragged()) {
            if let Some(pos) = h.interact_pointer_pos() {
                let end = geo.time_at(seg.day, pos.y, 24 * 60).max(at + Duration::minutes(i64::from(SNAP_MIN)));
                let pr = span_rect(geo, seg.day, at.max(add_days(geo.start, seg.day as i64).and_time(NaiveTime::MIN)), end);
                let pr = Rect::from_min_max(egui::pos2(r.left(), pr.top()), egui::pos2(r.right(), pr.bottom()));
                p.rect(pr, theme::radius(), color.gamma_multiply(0.25), Stroke::new(1.5, color), StrokeKind::Inside);
                p.text(pr.left_bottom() + egui::vec2(6.0, -3.0), Align2::LEFT_BOTTOM, format!("ends {}", widgets::friendly_time(end.time())), FontId::proportional(11.0), lk.text);
            }
        }
    }
    if let Some(h) = handle {
        if h.drag_stopped() {
            if let Some(pos) = h.interact_pointer_pos().or_else(|| ui.ctx().pointer_latest_pos()) {
                let end = geo.time_at(seg.day, pos.y, 24 * 60).max(at + Duration::minutes(i64::from(SNAP_MIN)));
                acts.resize_event = Some((id, at, end));
            }
        }
    }
    if !read_only && resp.drag_started() {
        let grab = resp
            .interact_pointer_pos()
            .map(|pos| {
                let midnight = add_days(geo.start, seg.day as i64).and_time(NaiveTime::MIN);
                let minutes = (((pos.y - geo.top) / geo.hour_h) * 60.0) as i64;
                (midnight + Duration::minutes(minutes) - at).num_minutes().max(0)
            })
            .unwrap_or(0);
        egui::DragAndDrop::set_payload(ui.ctx(), DragEvent { id, at, grab_min: grab });
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_ui(|ui| super::planner::event_tooltip(ui, st, id, at));
    if resp.clicked() {
        acts.select_event = Some((id, at));
        acts.select_day = Some(add_days(geo.start, seg.day as i64));
    }
    resp.context_menu(|ui| {
        super::planner::event_menu(ui, st, id, at);
    });
}

/// Title, then time, then place: each on its own line, and only the lines
/// that fit (a short block shows its title and start time side by side).
#[allow(clippy::too_many_arguments)]
fn block_text(p: &egui::Painter, inner: Rect, clip: Rect, title: &str, at: NaiveDateTime, len: Duration, place: &str, lk: &super::EventLook) {
    const LINE: f32 = 16.0;
    let lines = ((inner.height() + 2.0) / LINE).floor().max(1.0) as usize;
    let line = |text: &str, font: FontId, color: Color32, rows: usize| {
        let mut job = LayoutJob::single_section(text.to_owned(), TextFormat { font_id: font, color, ..Default::default() });
        job.wrap = TextWrapping { max_width: inner.width(), max_rows: rows, break_anywhere: rows == 1, overflow_character: Some('\u{2026}') };
        p.layout_job(job)
    };
    let p = p.with_clip_rect(clip);
    if lines == 1 {
        let mut job = LayoutJob::default();
        job.append(title, 0.0, TextFormat { font_id: theme::bold(12.0), color: lk.text, ..Default::default() });
        job.append(&format!("  {}", widgets::friendly_time(at.time())), 0.0, TextFormat { font_id: FontId::proportional(11.0), color: lk.muted, ..Default::default() });
        job.wrap = TextWrapping::truncate_at_width(inner.width());
        let g = p.layout_job(job);
        p.galley(egui::pos2(inner.left(), inner.center().y - g.size().y * 0.5), g, lk.text);
        return;
    }
    // A long title may take a second line when the block is tall enough for
    // the time below it as well.
    let title_rows = if lines >= 3 && inner.width() >= 60.0 { 2 } else { 1 };
    let g = line(title, theme::bold(12.0), lk.text, title_rows);
    let mut y = inner.top();
    let used = g.rows.len().max(1);
    p.galley(egui::pos2(inner.left(), y), g, lk.text);
    y += used as f32 * LINE;
    let mut left = lines.saturating_sub(used);
    if left > 0 {
        // A clipped end time can suggest a different duration. Show just the
        // start when there isn't room for the complete range.
        let time = |s: &str| line(s, FontId::proportional(11.0), lk.muted, 1);
        let mut when = time(&events::time_range(at, at + len, false));
        if when.elided {
            when = time(&widgets::friendly_time(at.time()));
        }
        if !when.elided {
            p.galley(egui::pos2(inner.left(), y), when, lk.muted);
        }
        y += LINE;
        left -= 1;
    }
    if left > 0 && !place.is_empty() {
        let location = line(place, FontId::proportional(11.0), lk.muted, 1);
        if !location.elided || inner.width() >= 60.0 {
            p.galley(egui::pos2(inner.left(), y), location, lk.muted);
        }
    }
}

fn task_marker(ui: &mut egui::Ui, st: &mut AppState, geo: &Geo, seg: &Seg, (idx, id, done): (usize, Id, bool), pal: &Palette, acts: &mut Acts) {
    let full = seg_rect(geo, seg, MIN_BLOCK_H);
    let r = Rect::from_min_size(full.min, egui::vec2(full.width(), MIN_BLOCK_H - 2.0));
    let eid = crate::split::id(("magnetite.tg.task", id));
    let resp = ui.interact(r, eid, Sense::click_and_drag());
    let ring_c = layout::ring_center(r);
    let ring = ui.interact(Rect::from_center_size(ring_c, egui::vec2(16.0, 16.0)).intersect(r), eid.with("ring"), Sense::click());
    {
        let Some(t) = task_at(st, idx, id) else { return };
        let list = widgets::list_color(&st.store, t.list);
        let overdue = t.is_overdue(st.now);
        let alpha = if resp.dragged() { 0.4 } else { 1.0 };
        let p = &ui.painter_at(r);
        let bg = ui.visuals().panel_fill;
        // Opaque, so a task in front of an event stays readable.
        p.rect_filled(r, theme::radius(), fade(if resp.hovered() { ui.visuals().widgets.hovered.weak_bg_fill } else { bg }, alpha));
        let outline = if overdue { pal.danger } else { list };
        p.rect_stroke(r, theme::radius(), Stroke::new(1.0, fade(outline.gamma_multiply(0.8), alpha)), StrokeKind::Inside);
        super::paint_ring(p, ring_c, 5.0, fade(list, alpha), done, ring.hovered(), pal);
        if r.width() >= layout::TASK_LABEL_WIDTH && ui.is_rect_visible(r) {
            let color = if done { pal.muted } else if overdue { pal.danger } else { ui.visuals().text_color() };
            let time = t.due_time.filter(|_| r.width() >= 96.0).map(widgets::friendly_time);
            let mut job = LayoutJob::default();
            if let Some(time) = time {
                job.append(&format!("{time}  "), 0.0, TextFormat::simple(FontId::proportional(11.0), fade(pal.muted, alpha)));
            }
            let strike = if done { Stroke::new(1.0, color) } else { Stroke::NONE };
            job.append(&t.title, 0.0, TextFormat { font_id: FontId::proportional(12.0), color: fade(color, alpha), strikethrough: strike, ..Default::default() });
            job.wrap = TextWrapping::truncate_at_width(r.width() - 26.0);
            let galley = p.layout_job(job);
            p.galley(egui::pos2(r.left() + 20.0, r.center().y - galley.size().y / 2.0), galley, color);
        }
    }
    if ring.on_hover_text(if done { "Mark not done" } else { "Complete" }).clicked() {
        acts.toggle_done = Some(id);
    }
    resp.dnd_set_drag_payload(DragTask(id));
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_ui(|ui| super::task_tooltip(ui, st, id, None));
    if resp.clicked() {
        acts.select_task = Some(id);
    }
    resp.context_menu(|ui| views::task_context_menu(ui, st, id));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(top: i64, bottom: i64) -> Seg {
        Seg { kind: Kind::Task { idx: 0, id: 0, done: false }, day: 0, top, bottom, ends_here: true, col: 0, cols: 1 }
    }

    #[test]
    fn timed_blocks_have_matching_gutters_even_when_they_overlap() {
        let start = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        for col_w in [37.5, 120.0, 305.0] {
            let geo = Geo { start, days: 7, left: GUTTER, top: 10.0, hour_h: 48.0, col_w };
            for cols in [1, 2, 3, 12] {
                let mut prev = geo.left;
                let mut gap = 0.0;
                for col in 0..cols {
                    let r = seg_rect(&geo, &Seg { cols, col, ..seg(540, 545) }, MIN_BLOCK_H);
                    assert!(r.is_positive());
                    assert_eq!(r.height(), MIN_BLOCK_H - 2.0);
                    if col == 0 {
                        gap = r.left() - prev;
                        assert!(gap > 0.0);
                    }
                    assert!((r.left() - prev - gap).abs() < 0.001);
                    prev = r.right();
                }
                assert!((geo.left + col_w - prev - gap).abs() < 0.001);
            }
        }
    }

    #[test]
    fn overlapping_items_share_the_column() {
        // 9–10, 9:30–11 and 10–10:30 overlap; 12–13 stands alone.
        let mut segs = vec![seg(540, 600), seg(570, 660), seg(600, 630), seg(720, 780)];
        assign_columns(&mut segs, &[0, 1, 2, 3], 20);
        let cols: Vec<_> = segs.iter().map(|s| (s.col, s.cols)).collect();
        assert_eq!(cols, [(0, 2), (1, 2), (0, 2), (0, 1)]);
        // Back-to-back items don't overlap.
        let mut segs = vec![seg(540, 600), seg(600, 660)];
        assign_columns(&mut segs, &[0, 1], 20);
        assert!(segs.iter().all(|s| s.cols == 1));
        // At a short hour height a 30-minute block is drawn taller than 30
        // minutes, so the next one moves beside it instead of under it.
        let mut segs = vec![seg(540, 570), seg(570, 600)];
        assign_columns(&mut segs, &[0, 1], 45);
        assert!(segs.iter().all(|s| s.cols == 2));
    }
}

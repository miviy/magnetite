//! Small reusable widgets and formatting helpers shared by all views.

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime};
use eframe::egui::{self, Color32, RichText};

use crate::model::{Priority, Task, TaskStore};
use crate::textbox;
use crate::theme::{self, Palette};

/// Inset content from the edges of a modal, independently of popup menus.
pub fn dialog_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::window(&ctx.global_style())
        .inner_margin(if ctx.content_rect().width() < 440.0 { 14 } else { 22 })
}

/// Room for action labels and submenu arrows. egui's default menu style
/// removes almost all horizontal button padding.
pub fn menu(ui: &mut egui::Ui) {
    ui.set_min_width(172.0_f32.min((ui.ctx().content_rect().width() - 24.0).max(0.0)));
    let spacing = ui.spacing_mut();
    spacing.button_padding = egui::vec2(8.0, 3.0);
    spacing.interact_size.y += 3.0;
    spacing.item_spacing.y = 2.0;
}

/// Taller action menus can outgrow a small or zoomed window. Keep the
/// last item reachable and leave room for the frame.
pub fn actions_menu(ui: &mut egui::Ui, items: impl FnOnce(&mut egui::Ui)) {
    menu(ui);
    let height = (ui.ctx().content_rect().height() - 32.0).max(80.0);
    egui::ScrollArea::vertical().max_height(height).show(ui, items);
}

/// Painted at the current display scale, with a larger keyboard and pointer target.
/// `keys`: the focus mode shortcut as shown, or empty without one.
pub fn sidebar_toggle(ui: &mut egui::Ui, shown: bool, keys: &str) -> egui::Response {
    let label = if shown { "Hide sidebar" } else { "Show sidebar" };
    let button = egui::Button::new("").frame_when_inactive(false).min_size(egui::vec2(28.0, 26.0));
    let response = ui.add(button);
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), shown, label));
    let icon = egui::Rect::from_center_size(response.rect.center(), egui::vec2(17.0, 14.0));
    let c = theme::current(ui);
    let visible = ui.ctx().animate_bool_responsive(response.id.with("visible"), shown);
    let color = if response.hovered() || response.has_focus() { c.text } else { c.muted };
    let stroke = egui::Stroke::new(1.3, color);
    let pane = egui::Rect::from_min_size(icon.min, egui::vec2(6.0, icon.height()));
    ui.painter().rect_filled(pane, egui::CornerRadius { nw: 3, sw: 3, ..Default::default() }, color.gamma_multiply(0.32 * visible));
    ui.painter().rect_stroke(icon, 3, stroke, egui::StrokeKind::Inside);
    let divider = icon.left() + 5.5;
    ui.painter().line_segment([egui::pos2(divider, icon.top() + 1.0), egui::pos2(divider, icon.bottom() - 1.0)], stroke);
    response.on_hover_ui(|ui| {
        if keys.is_empty() {
            ui.label(label);
        } else {
            ui.label(format!("{label} ({keys})"));
        }
    })
}

pub fn priority_color(p: Priority, pal: &Palette) -> Color32 {
    match p {
        Priority::High => pal.danger,
        Priority::Medium => pal.warn,
        Priority::Low => pal.accent,
        Priority::None => pal.muted,
    }
}

pub fn list_color(store: &TaskStore, list: u64) -> Color32 {
    store.list(list).map(|l| theme::rgb(l.color)).unwrap_or(Color32::GRAY)
}

/// Human-friendly relative date: "Today", "Tomorrow", "Yesterday", "Mon",
/// "Nov 28", or "Nov 28, 2027" for other years.
pub fn friendly_date(d: NaiveDate, today: NaiveDate) -> String {
    let diff = (d - today).num_days();
    match diff {
        0 => "Today".into(),
        1 => "Tomorrow".into(),
        -1 => "Yesterday".into(),
        2..=6 => d.format("%a").to_string(),
        _ if d.year() == today.year() => d.format("%b %-d").to_string(),
        _ => d.format("%b %-d, %Y").to_string(),
    }
}

thread_local! {
    /// Settings > General > Clock, for the window's thread: `theme::apply`
    /// sets it. Per thread, so tests that draw in parallel don't share it.
    static CLOCK_24H: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Show times on a 24-hour clock (15:30) or a 12-hour one (3:30pm).
pub fn set_clock_24h(on: bool) {
    CLOCK_24H.with(|c| c.set(on));
}

pub fn clock_24h() -> bool {
    CLOCK_24H.with(std::cell::Cell::get)
}

/// A time as the window shows it: "3pm" and "3:30pm", or "15:00" and "15:30".
pub fn friendly_time(t: NaiveTime) -> String {
    use chrono::Timelike;
    if clock_24h() {
        t.format("%H:%M").to_string()
    } else if t.minute() == 0 {
        t.format("%-I%P").to_string()
    } else {
        t.format("%-I:%M%P").to_string()
    }
}

/// A time as typed into a note by the Time tool: "3:30 PM" or "15:30".
pub fn written_time(t: NaiveTime) -> String {
    if clock_24h() { t.format("%H:%M").to_string() } else { t.format("%-I:%M %p").to_string() }
}

/// Due label and colour for a task row, or `None` when it has no due date.
pub fn due_label(t: &Task, now: NaiveDateTime, pal: &Palette) -> Option<(String, Color32)> {
    let d = t.due?;
    let today = now.date();
    let mut s = friendly_date(d, today);
    if let Some(time) = t.due_time {
        s.push(' ');
        s.push_str(&friendly_time(time));
    }
    let color = if t.is_done() {
        pal.muted
    } else if t.is_overdue(now) {
        pal.danger
    } else if d == today {
        pal.ok
    } else if (d - today).num_days() <= 2 {
        pal.warn
    } else {
        pal.muted
    };
    Some((s, color))
}

/// Small rounded "pill" label (tags, list names).
pub fn pill(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    pill_filled(ui, text, color, color.gamma_multiply(0.15))
}

/// A pill whose background isn't a tint of its text colour.
pub fn pill_filled(ui: &mut egui::Ui, text: &str, color: Color32, fill: Color32) -> egui::Response {
    pill_with_room(ui, text, color, fill, 0)
}

/// [`pill_filled`] with `room` points left free after the text, for a small icon.
pub fn pill_with_room(ui: &mut egui::Ui, text: &str, color: Color32, fill: Color32, room: i8) -> egui::Response {
    let rt = RichText::new(text).small().color(color);
    egui::Frame::new()
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin { right: 6 + room, ..egui::Margin::symmetric(6, 1) })
        .show(ui, |ui| ui.label(rt))
        .response
}

/// A button showing a date that opens a calendar popup to pick one.
/// Returns `true` when the value changed. `None` means "no date"; the popup
/// offers a Clear action plus quick picks (Today, Tomorrow, Next week).
pub fn date_picker_button(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    value: &mut Option<NaiveDate>,
    today: NaiveDate,
    week_starts_monday: bool,
) -> bool {
    let text = match *value {
        Some(d) => RichText::new(friendly_date(d, today)),
        None => RichText::new("Set date").color(ui.visuals().weak_text_color()),
    };
    date_picker_with(ui, id_salt, text, value, today, week_starts_monday)
}

/// [`date_picker_button`] that always reads `label` (for menus).
pub fn date_picker_labeled(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    value: &mut Option<NaiveDate>,
    today: NaiveDate,
    week_starts_monday: bool,
) -> bool {
    date_picker_with(ui, id_salt, RichText::new(label), value, today, week_starts_monday)
}

fn date_picker_with(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    text: RichText,
    value: &mut Option<NaiveDate>,
    today: NaiveDate,
    week_starts_monday: bool,
) -> bool {
    use egui::containers::menu::{is_in_menu, MenuButton, MenuConfig, SubMenuButton};
    let mut changed = false;
    ui.push_id(id_salt, |ui| {
        // The month shown in the open popup lives in egui's temp memory, keyed
        // by this picker's id. It is removed again when the popup closes.
        let month_key = ui.id().with("date_picker_month");
        let button = egui::Button::new((crate::icons::slot(ui), text));
        // Clicks inside the calendar (month navigation) must not close it.
        let config = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let content = |ui: &mut egui::Ui| calendar_popup(ui, month_key, value, today, week_starts_monday);
        let (resp, inner) = if is_in_menu(ui) {
            SubMenuButton::from_button(button.right_text(SubMenuButton::RIGHT_ARROW)).config(config).ui(ui, content)
        } else {
            MenuButton::from_button(button).config(config).ui(ui, content)
        };
        let icon_color = ui.style().interact(&resp).text_color();
        crate::icons::paint_leading(ui, &resp, crate::icons::Icon::Calendar, icon_color);
        match inner {
            Some(r) => changed = r.inner,
            None => {
                if ui.data(|d| d.get_temp::<i32>(month_key)).is_some() {
                    ui.data_mut(|d| d.remove::<i32>(month_key));
                }
            }
        }
        if let Some(d) = *value {
            resp.on_hover_ui(|ui| {
                ui.label(d.format("%A, %B %-d, %Y").to_string());
            });
        } else {
            resp.on_hover_text("Pick a date");
        }
    });
    changed
}

/// Truncate to `max` chars with an ellipsis.
pub fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly() {
        let t = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        assert_eq!(friendly_date(t, t), "Today");
        assert_eq!(friendly_date(t.succ_opt().unwrap(), t), "Tomorrow");
        assert_eq!(friendly_date(NaiveDate::from_ymd_opt(2027, 1, 5).unwrap(), t), "Jan 5, 2027");
        assert_eq!(friendly_time(NaiveTime::from_hms_opt(17, 0, 0).unwrap()), "5pm");
        assert_eq!(friendly_time(NaiveTime::from_hms_opt(9, 30, 0).unwrap()), "9:30am");
        assert_eq!(ellipsize("abcdef", 4), "abc…");
    }

    #[test]
    fn primary_and_segment_hover_change_fill_without_moving() {
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        theme::apply(&ctx, &Default::default());
        let frame = |events| {
            let mut button = egui::Rect::NOTHING;
            let mut segment = egui::Rect::NOTHING;
            let output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                button = ui.add(primary(ui, "Add")).rect;
                let id = ui.next_auto_id().with(("segment", "Week"));
                let options = [(0, "Day", String::new()), (1, "Week", String::new())];
                let mut choice = 0;
                segmented(ui, &mut choice, &options, false);
                segment = ui.ctx().read_response(id).unwrap().rect;
            });
            let fill = |rect: egui::Rect| {
                output.shapes.iter().rev().find_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.rect.contains(rect.center()) && r.fill.a() > 0 => Some(r.fill),
                    _ => None,
                }).unwrap()
            };
            ([button, segment], [fill(button), fill(segment)])
        };
        let (bounds, fills) = frame(vec![]);
        for (index, rect) in bounds.iter().enumerate() {
            let (hovered, colors) = frame(vec![egui::Event::PointerMoved(rect.center())]);
            assert_eq!(bounds, hovered);
            assert_ne!(fills[index], colors[index]);
            for _ in 0..12 {
                assert_eq!(bounds, frame(vec![]).0);
            }
            assert!(!ctx.has_requested_repaint());
        }
    }
}

// ---------------------------------------------------------------------------
// Date picker internals (calendar popup + pure date math)
// ---------------------------------------------------------------------------

/// Size of one day cell in the calendar popup.
const CAL_CELL: egui::Vec2 = egui::vec2(32.0, 26.0);
/// Earliest / latest month index the calendar navigates to (years 1..=9999).
const CAL_MIN_MONTH: i32 = 12;
const CAL_MAX_MONTH: i32 = 9999 * 12 + 11;

/// Contents of the date picker popup. Returns `true` when `value` changed.
fn calendar_popup(
    ui: &mut egui::Ui,
    month_key: egui::Id,
    value: &mut Option<NaiveDate>,
    today: NaiveDate,
    week_starts_monday: bool,
) -> bool {
    use egui::{pos2, vec2, Align2, FontId, Rect, Sense, Stroke, StrokeKind};

    let original = *value;
    let mut month = ui
        .data(|d| d.get_temp::<i32>(month_key))
        .unwrap_or_else(|| month_index(value.unwrap_or(today)))
        .clamp(CAL_MIN_MONTH, CAL_MAX_MONTH);
    let accent = ui.visuals().hyperlink_color;
    let text_color = ui.visuals().text_color();
    let muted = ui.visuals().weak_text_color();
    let grid_w = CAL_CELL.x * 7.0;
    ui.set_min_width(grid_w);
    ui.set_max_width(grid_w);

    // Quick picks.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.spacing_mut().button_padding.x = 4.0;
        for (label, d) in quick_picks(today, week_starts_monday) {
            let r = ui.add(egui::Button::selectable(*value == Some(d), RichText::new(label).small()));
            if r.clicked() {
                *value = Some(d);
                ui.close();
            }
            r.on_hover_text(d.format("%a, %b %-d, %Y").to_string());
        }
    });
    ui.separator();

    // Month header: ⏴  November 2026  ⏵
    let (hrect, _) = ui.allocate_exact_size(vec2(grid_w, 24.0), Sense::hover());
    let prev_rect = Rect::from_min_size(hrect.min, vec2(28.0, hrect.height()));
    let next_rect = Rect::from_min_size(pos2(hrect.right() - 28.0, hrect.top()), vec2(28.0, hrect.height()));
    if ui.place(prev_rect, egui::Button::new("\u{23F4}").frame(false)).on_hover_text("Previous month").clicked() {
        month = (month - 1).max(CAL_MIN_MONTH);
    }
    if ui.place(next_rect, egui::Button::new("\u{23F5}").frame(false)).on_hover_text("Next month").clicked() {
        month = (month + 1).min(CAL_MAX_MONTH);
    }
    let label_rect = Rect::from_min_max(pos2(prev_rect.right(), hrect.top()), pos2(next_rect.left(), hrect.bottom()));
    let current = month_index(today);
    let label_resp = ui.interact(label_rect, month_key.with("label"), Sense::click());
    if month != current {
        if label_resp.clicked() {
            month = current;
        }
        label_resp.on_hover_text("Back to the current month");
    }
    let (y, m) = month_from_index(month);
    ui.painter().text(
        label_rect.center(),
        Align2::CENTER_CENTER,
        format!("{} {y}", month_name(m)),
        theme::bold(14.0),
        text_color,
    );

    // Weekday names.
    let (wrect, _) = ui.allocate_exact_size(vec2(grid_w, 18.0), Sense::hover());
    let small = FontId::proportional(11.0);
    for (i, name) in weekday_headers(week_starts_monday).iter().enumerate() {
        let c = pos2(wrect.left() + CAL_CELL.x * (i as f32 + 0.5), wrect.center().y);
        ui.painter().text(c, Align2::CENTER_CENTER, *name, small.clone(), muted);
    }

    // 6 x 7 day grid.
    let (grect, _) = ui.allocate_exact_size(vec2(grid_w, CAL_CELL.y * 6.0), Sense::hover());
    if let Some(start) = month_grid_start(month, week_starts_monday) {
        let body = FontId::proportional(13.0);
        let hover_fill = ui.visuals().widgets.hovered.weak_bg_fill;
        for i in 0..42u64 {
            let Some(d) = start.checked_add_days(chrono::Days::new(i)) else { break };
            let (row, col) = ((i / 7) as f32, (i % 7) as f32);
            let cell = Rect::from_min_size(grect.min + vec2(col * CAL_CELL.x, row * CAL_CELL.y), CAL_CELL);
            let r = ui.interact(cell, month_key.with(("day", i)), Sense::click());
            let in_month = d.year() == y && d.month() == m;
            let selected = *value == Some(d);
            let is_today = d == today;
            let mark = cell.shrink2(vec2(3.0, 1.5));
            let fg = if selected {
                contrast_text(accent)
            } else if in_month {
                text_color
            } else {
                muted.gamma_multiply(0.7)
            };
            if selected {
                ui.painter().rect_filled(mark, theme::radius(), accent);
            } else if r.hovered() {
                ui.painter().rect_filled(mark, theme::radius(), hover_fill);
            }
            if is_today && !selected {
                ui.painter().rect_stroke(mark, theme::radius(), Stroke::new(1.5, accent), StrokeKind::Inside);
            }
            ui.painter().text(cell.center(), Align2::CENTER_CENTER, d.day().to_string(), body.clone(), fg);
            if r.clicked() {
                *value = Some(d);
                ui.close();
            }
        }
    }

    // Footer: the chosen date + Clear.
    if let Some(d) = *value {
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new(d.format("%a, %b %-d, %Y").to_string()).small().color(muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new("Clear").small()).on_hover_text("Remove the date").clicked() {
                    *value = None;
                        ui.close();
                }
            });
        });
    }

    ui.data_mut(|d| d.insert_temp(month_key, month));
    *value != original
}

/// Months since year 0 (`year * 12 + month0`): easy month arithmetic.
fn month_index(d: NaiveDate) -> i32 {
    d.year() * 12 + d.month0() as i32
}

/// Inverse of [`month_index`]: `(year, month 1..=12)`.
fn month_from_index(idx: i32) -> (i32, u32) {
    (idx.div_euclid(12), idx.rem_euclid(12) as u32 + 1)
}

/// The date shown in the top-left cell of the 6-week grid for a month:
/// the first day of the week containing the 1st.
fn month_grid_start(idx: i32, week_starts_monday: bool) -> Option<NaiveDate> {
    let (y, m) = month_from_index(idx);
    let first = NaiveDate::from_ymd_opt(y, m, 1)?;
    let offset = if week_starts_monday {
        first.weekday().num_days_from_monday()
    } else {
        first.weekday().num_days_from_sunday()
    };
    first.checked_sub_days(chrono::Days::new(offset as u64))
}

/// First day of the week after the one containing `today`.
fn start_of_next_week(today: NaiveDate, week_starts_monday: bool) -> NaiveDate {
    let into_week = if week_starts_monday {
        today.weekday().num_days_from_monday()
    } else {
        today.weekday().num_days_from_sunday()
    };
    today.checked_add_days(chrono::Days::new(7 - into_week as u64)).unwrap_or(today)
}

/// The 1st of the month after `today`'s.
fn start_of_next_month(today: NaiveDate) -> NaiveDate {
    let (y, m) = month_from_index(month_index(today) + 1);
    NaiveDate::from_ymd_opt(y, m, 1).unwrap_or(today)
}

/// Quick-pick shortcuts shown above the calendar.
fn quick_picks(today: NaiveDate, week_starts_monday: bool) -> [(&'static str, NaiveDate); 4] {
    [
        ("Today", today),
        ("Tomorrow", today.succ_opt().unwrap_or(today)),
        ("Next week", start_of_next_week(today, week_starts_monday)),
        ("Next month", start_of_next_month(today)),
    ]
}

fn weekday_headers(week_starts_monday: bool) -> [&'static str; 7] {
    if week_starts_monday {
        ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
    } else {
        ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]
    }
}

fn month_name(m: u32) -> &'static str {
    const NAMES: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    NAMES.get(m.wrapping_sub(1) as usize).copied().unwrap_or("")
}

/// How well `text` reads on `bg` (both opaque), as lightness contrast after
/// APCA 0.0.98G: about 0 (unreadable) to 106, positive for dark text on a
/// light colour and negative for light text on a dark one. Unlike the older
/// WCAG ratio it tells the two apart, so white on a mid blue rates as
/// readable, as people find it. 60 and up reads well at UI sizes; under 45
/// is hard to read.
pub fn text_contrast(text: Color32, bg: Color32) -> f32 {
    fn lum(c: Color32) -> f32 {
        let ch = |v: u8| (f32::from(v) / 255.0).powf(2.4);
        let y = 0.212_672_9 * ch(c.r()) + 0.715_152_2 * ch(c.g()) + 0.072_175 * ch(c.b());
        // Near black, screens and eyes tell shades apart less.
        if y < 0.022 { y + (0.022 - y).powf(1.414) } else { y }
    }
    let (t, b) = (lum(text), lum(bg));
    if b > t {
        let s = (b.powf(0.56) - t.powf(0.57)) * 1.14;
        if s < 0.1 { 0.0 } else { (s - 0.027) * 100.0 }
    } else {
        let s = (b.powf(0.65) - t.powf(0.62)) * 1.14;
        if s > -0.1 { 0.0 } else { (s + 0.027) * 100.0 }
    }
}

/// Black or white, whichever reads better on `bg`.
pub fn contrast_text(bg: Color32) -> Color32 {
    if text_contrast(Color32::BLACK, bg).abs() > text_contrast(Color32::WHITE, bg).abs() {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

/// `wanted` when it reads well enough on `bg`, else black or white.
pub fn readable_on(wanted: Color32, bg: Color32) -> Color32 {
    if text_contrast(wanted, bg).abs() >= 45.0 { wanted } else { contrast_text(bg) }
}

#[cfg(test)]
mod date_picker_tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn month_index_roundtrip() {
        for (y, m) in [(2026, 1), (2026, 12), (1, 1), (9999, 12), (2000, 2)] {
            let idx = month_index(d(y, m, 15));
            assert_eq!(month_from_index(idx), (y, m));
        }
        assert_eq!(month_from_index(month_index(d(2026, 12, 1)) + 1), (2027, 1));
        assert_eq!(month_from_index(month_index(d(2026, 1, 1)) - 1), (2025, 12));
    }

    #[test]
    fn grid_start_respects_week_start() {
        // 2026-11-01 is a Sunday.
        let nov = month_index(d(2026, 11, 1));
        assert_eq!(month_grid_start(nov, true), Some(d(2026, 10, 26)));
        assert_eq!(month_grid_start(nov, false), Some(d(2026, 11, 1)));
        // 2026-06-01 is a Monday.
        let jun = month_index(d(2026, 6, 1));
        assert_eq!(month_grid_start(jun, true), Some(d(2026, 6, 1)));
        assert_eq!(month_grid_start(jun, false), Some(d(2026, 5, 31)));
    }

    #[test]
    fn six_weeks_always_cover_the_month() {
        let mut idx = month_index(d(2020, 1, 1));
        let end = month_index(d(2032, 12, 1));
        while idx <= end {
            for monday in [true, false] {
                let start = month_grid_start(idx, monday).unwrap();
                let (y, m) = month_from_index(idx);
                let first = d(y, m, 1);
                let last = start_of_next_month(first).pred_opt().unwrap();
                assert!(start <= first);
                assert!((last - start).num_days() < 42, "{y}-{m} overflows the grid");
                // The grid starts on the configured first weekday.
                let wd = if monday { start.weekday().num_days_from_monday() } else { start.weekday().num_days_from_sunday() };
                assert_eq!(wd, 0);
            }
            idx += 1;
        }
    }

    #[test]
    fn grid_start_extreme_months_do_not_panic() {
        assert!(month_grid_start(CAL_MIN_MONTH, true).is_some());
        assert!(month_grid_start(CAL_MAX_MONTH, false).is_some());
        // Out-of-range indices yield None instead of panicking.
        assert!(month_grid_start(i32::MAX / 2, true).is_none());
    }

    #[test]
    fn next_week_and_month() {
        // Friday 2026-11-20.
        let fri = d(2026, 11, 20);
        assert_eq!(start_of_next_week(fri, true), d(2026, 11, 23));
        assert_eq!(start_of_next_week(fri, false), d(2026, 11, 22));
        // On the first day of a week, "next week" is 7 days later.
        assert_eq!(start_of_next_week(d(2026, 11, 16), true), d(2026, 11, 23));
        assert_eq!(start_of_next_week(d(2026, 11, 22), false), d(2026, 11, 29));
        // Sunday with a Monday start: tomorrow.
        assert_eq!(start_of_next_week(d(2026, 11, 22), true), d(2026, 11, 23));
        assert_eq!(start_of_next_month(fri), d(2026, 12, 1));
        assert_eq!(start_of_next_month(d(2026, 12, 31)), d(2027, 1, 1));
        let picks = quick_picks(fri, true);
        assert_eq!(picks[0].1, fri);
        assert_eq!(picks[1].1, d(2026, 11, 21));
    }

    #[test]
    fn names_and_contrast() {
        assert_eq!(month_name(1), "January");
        assert_eq!(month_name(12), "December");
        assert_eq!(month_name(0), "");
        assert_eq!(month_name(13), "");
        assert_eq!(weekday_headers(true)[0], "Mo");
        assert_eq!(weekday_headers(false)[0], "Su");
        assert_eq!(contrast_text(Color32::from_rgb(94, 129, 244)), Color32::WHITE);
        assert_eq!(contrast_text(Color32::from_rgb(251, 188, 5)), Color32::BLACK);
        // Pale and mid accents of the built-in themes (Dracula, Rose Pine).
        assert_eq!(contrast_text(Color32::from_rgb(0xbd, 0x93, 0xf9)), Color32::BLACK);
        assert_eq!(contrast_text(Color32::from_rgb(0xeb, 0xbc, 0xba)), Color32::BLACK);
        assert_eq!(contrast_text(Color32::from_rgb(30, 30, 46)), Color32::WHITE);
        assert_eq!(text_contrast(Color32::WHITE, Color32::WHITE), 0.0);
        assert!(text_contrast(Color32::BLACK, Color32::WHITE) > 100.0);
        assert!(text_contrast(Color32::WHITE, Color32::BLACK) < -100.0);
        // Red on the dark Find background reads badly, so text there turns light.
        let find = Color32::from_rgb(117, 77, 35);
        assert_eq!(readable_on(Color32::from_rgb(0xdc, 0x32, 0x2f), find), Color32::WHITE);
        let light = Color32::from_gray(220);
        assert_eq!(readable_on(light, find), light);
    }
}

// ---------------------------------------------------------------------------
// Navigation rows, segmented controls and search fields
// ---------------------------------------------------------------------------

/// Height of a sidebar or settings navigation row.
pub const NAV_ROW_H: f32 = 32.0;
/// Left edge of a navigation row's icon column, and of its label.
pub const NAV_ICON_X: f32 = 10.0;
pub const NAV_LABEL_X: f32 = 36.0;

/// What a navigation row shows before its label.
#[derive(Clone, Copy, Debug)]
pub enum NavMark {
    Icon(crate::icons::Icon, Option<Color32>),
    /// A list's colour.
    Dot(Color32),
    /// A collapsible group (open or closed), in a colour of its own if it has one.
    Disclosure(bool, Option<Color32>),
}

/// Background of a navigation row or list item: the selection tint, the hover
/// tint, or nothing. Every list in the app highlights its current item this way.
pub fn paint_item_bg(ui: &egui::Ui, rect: egui::Rect, selected: bool, hovered: bool) {
    let fill = if selected {
        Some(theme::selected_fill(ui.visuals()))
    } else if hovered {
        Some(ui.visuals().widgets.hovered.weak_bg_fill)
    } else {
        None
    };
    if let Some(fill) = fill {
        ui.painter().rect_filled(rect, theme::radius(), fill);
    }
}

/// Paint a row mark centred on `center`. Selected rows tint icons with the accent.
pub fn paint_mark(ui: &egui::Ui, center: egui::Pos2, mark: NavMark, selected: bool, accent: Color32) {
    let painter = ui.painter();
    let muted = ui.visuals().weak_text_color();
    match mark {
        NavMark::Icon(icon, color) => {
            let c = color.unwrap_or(if selected { accent } else { muted });
            crate::icons::paint_sized(painter, center, icon, c, 15.0);
        }
        NavMark::Dot(c) => {
            painter.circle_filled(center, 4.0, c);
        }
        NavMark::Disclosure(open, color) => crate::icons::disclosure(painter, center, open, color.unwrap_or(muted)),
    }
}

/// One clickable row in a sidebar or navigation list: mark, label and an
/// optional count on the right. `indent` shifts the mark and label together.
pub fn nav_row(
    ui: &mut egui::Ui,
    selected: bool,
    mark: NavMark,
    label: &str,
    count: Option<(usize, Color32)>,
    indent: f32,
    accent: Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), NAV_ROW_H), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, ui.is_enabled(), selected, label));
    if ui.is_rect_visible(rect) {
        paint_item_bg(ui, rect, selected, resp.hovered());
        if resp.has_focus() {
            ui.painter().rect_stroke(rect, theme::radius(), egui::Stroke::new(1.0, accent), egui::StrokeKind::Inside);
        }
        let vis = ui.visuals();
        let cy = rect.center().y;
        let left = rect.left() + indent;
        paint_mark(ui, egui::pos2(left + NAV_ICON_X + 7.0, cy), mark, selected, accent);
        // Keep the same truncation point as the selection moves.
        let font = egui::TextStyle::Body.resolve(ui.style());
        let small = egui::TextStyle::Small.resolve(ui.style());
        let count_text = count.filter(|(n, _)| *n > 0).map(|(n, c)| (n.to_string(), c));
        let count_w = count_text.as_ref().map_or(0.0, |(t, _)| {
            ui.painter().layout_no_wrap(t.clone(), small.clone(), Color32::PLACEHOLDER).size().x + 12.0
        });
        let label_x = left + NAV_LABEL_X;
        let max_w = (rect.right() - 8.0 - count_w - label_x).max(10.0);
        let color = if selected { vis.strong_text_color() } else { vis.text_color() };
        let mut job = egui::text::LayoutJob::single_section(label.to_owned(), egui::TextFormat::simple(font, color));
        job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
        let galley = ui.painter().layout_job(job);
        ui.painter().galley(egui::pos2(label_x, cy - galley.size().y / 2.0), galley, color);
        if let Some((text, c)) = count_text {
            ui.painter().text(egui::pos2(rect.right() - 9.0, cy), egui::Align2::RIGHT_CENTER, text, small, c);
        }
    }
    resp
}

/// Section tabs stack their icons above their labels. On short windows
/// the icons give way to the scrollable sidebar below.
pub fn section_tab(ui: &egui::Ui, rect: egui::Rect, selected: bool, icon: crate::icons::Icon, label: &str) -> egui::Response {
    use egui::{pos2, Align2, FontId, Stroke, StrokeKind};
    let response = ui.interact(rect, ui.id().with(("section", label)), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, ui.is_enabled(), selected, label));
    let c = theme::current(ui);
    let p = ui.painter_at(rect);
    let rect = rect.shrink2(egui::vec2(1.5, 0.0));
    let active = ui.ctx().animate_bool_responsive(response.id.with("active"), selected);
    let hover = ui.ctx().animate_bool_responsive(response.id.with("hover"), response.hovered());
    if active > 0.0 || hover > 0.0 {
        let base = theme::mix(c.sidebar, c.text, 0.07 * hover);
        let highlight = theme::mix(c.sidebar, c.accent, if ui.visuals().dark_mode { 0.16 } else { 0.12 });
        p.rect_filled(rect, theme::radius(), theme::mix(base, highlight, active));
    }
    if response.has_focus() {
        p.rect_stroke(rect, theme::radius(), Stroke::new(1.0, c.accent), StrokeKind::Inside);
    }
    let color = theme::mix(c.muted, c.text, active.max(hover));
    let mut y = rect.center().y;
    if rect.height() > 40.0 {
        crate::icons::paint_sized(&p, pos2(rect.center().x, y - 10.0), icon, theme::mix(color, c.accent, active), 18.0);
        y += 11.0;
    }
    let font = FontId::proportional(if rect.width() < 60.0 { 12.0 } else { 13.0 });
    let mut job = egui::text::LayoutJob::single_section(label.to_owned(), egui::TextFormat::simple(font, color));
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - 2.0).max(1.0));
    let galley = p.layout_job(job);
    let pos = Align2::CENTER_CENTER.anchor_size(pos2(rect.center().x, y), galley.size()).min;
    p.galley(pos, galley, color);
    response
}

/// The shared empty-state illustration is just two sheets and a line icon.
/// Keeping it in vector shapes makes it follow the theme and display scale.
pub fn empty_art(ui: &mut egui::Ui, icon: crate::icons::Icon) {
    use egui::{vec2, Rect, Stroke, StrokeKind};
    let (space, _) = ui.allocate_exact_size(vec2(86.0, 76.0), egui::Sense::hover());
    let c = theme::current(ui);
    let p = ui.painter();
    let back = Rect::from_center_size(space.center() + vec2(-6.0, -5.0), vec2(46.0, 52.0));
    let top = back.translate(vec2(12.0, 10.0));
    let radius = theme::card_radius();
    p.rect(back, radius, theme::mix(c.base, c.accent, 0.15), Stroke::new(1.0, theme::mix(c.border, c.accent, 0.35)), StrokeKind::Inside);
    p.rect(top, radius, c.surface, Stroke::new(1.0, theme::mix(c.border, c.accent, 0.50)), StrokeKind::Inside);
    crate::icons::paint_sized(p, top.center(), icon, c.accent, 23.0);
}

/// The same high-contrast action in Notes, Calendar and quick add.
pub fn primary(ui: &egui::Ui, label: &'static str) -> egui::Button<'static> {
    let accent = theme::current(ui).accent;
    let text = contrast_text(accent);
    // Read the same interaction as egui's Button before overriding its fill.
    // Shade away from the label so its contrast only increases.
    let id = ui.next_auto_id();
    let response = ui.ctx().read_response(id);
    let hot = response.as_ref().is_some_and(|r| r.hovered() || r.has_focus());
    let pressed = response.is_some_and(|r| r.is_pointer_button_down_on());
    let hover = ui.ctx().animate_bool_responsive(id.with("primary-hover"), hot);
    let shade = if text == Color32::BLACK { Color32::WHITE } else { Color32::BLACK };
    let fill = theme::mix(accent, shade, if pressed { 0.18 } else { 0.10 * hover });
    egui::Button::new(RichText::new(label).font(theme::bold(13.0)).color(text))
        .fill(fill)
        .stroke(egui::Stroke::NONE)
        .min_size(egui::vec2(48.0, 29.0))
}

/// Width of one segment of [`segmented`] around its label.
fn segment_width(ui: &egui::Ui, font: &egui::FontId, label: &str) -> f32 {
    const PAD: f32 = 12.0;
    ui.painter().layout_no_wrap(label.to_owned(), font.clone(), Color32::PLACEHOLDER).size().x + 2.0 * PAD
}

/// A row of mutually exclusive choices on one track: `(value, label, tooltip)`,
/// where an empty tooltip shows none. Returns true when the value changed.
/// `fill` stretches the segments over the available width.
pub fn segmented<T: Copy + PartialEq>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str, String)], fill: bool) -> bool {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let h = 30.0;
    let widths: Vec<f32> = options.iter().map(|(_, label, _)| segment_width(ui, &font, label)).collect();
    let natural: f32 = widths.iter().sum::<f32>() + 4.0;
    // Filling the width: never wider than it, or the panel holding it
    // widens everything under it and its edge is cut off.
    let total = if fill && ui.available_width().is_finite() { ui.available_width() } else { natural };
    let extra = (total - natural) / options.len().max(1) as f32;
    let (track, track_resp) = ui.allocate_exact_size(egui::vec2(total, h), egui::Sense::hover());
    let vis = ui.visuals();
    let c = theme::current(ui);
    if ui.is_rect_visible(track) {
        ui.painter().rect_filled(track, theme::radius() * 1.33, vis.faint_bg_color);
    }
    let mut changed = false;
    let mut x = track.left() + 2.0;
    for ((option, label, tip), w) in options.iter().zip(widths) {
        let w = w + extra;
        let rect = egui::Rect::from_min_size(egui::pos2(x, track.top() + 2.0), egui::vec2(w, h - 4.0));
        x += w;
        let id = track_resp.id.with(("segment", *label));
        let resp = ui.interact(rect, id, egui::Sense::click());
        let selected = *value == *option;
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, ui.is_enabled(), selected, *label));
        if ui.is_rect_visible(rect) {
            let active = ui.ctx().animate_bool_responsive(id.with("active"), selected);
            let hover = ui.ctx().animate_bool_responsive(id.with("hover"), resp.hovered());
            if active > 0.0 || hover > 0.0 {
                let base = theme::mix(vis.faint_bg_color, vis.widgets.hovered.weak_bg_fill, hover);
                let fill = theme::mix(base, c.surface, active);
                let edge = egui::Stroke::new(1.0, c.border.gamma_multiply(active));
                ui.painter().rect(rect, theme::radius(), fill, edge, egui::StrokeKind::Inside);
            }
            if resp.has_focus() {
                ui.painter().rect_stroke(rect, theme::radius(), vis.selection.stroke, egui::StrokeKind::Inside);
            }
            let color = theme::mix(vis.weak_text_color(), vis.strong_text_color(), active.max(hover));
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, *label, font.clone(), color);
        }
        let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip.as_str()) };
        if resp.clicked() && !selected {
            *value = *option;
            changed = true;
        }
    }
    changed
}

/// A single-line search or filter field with a magnifier inside it.
pub fn search_field(ui: &mut egui::Ui, text: &mut String, hint: &str, width: f32) -> egui::Response {
    search_field_as(ui, None, text, hint, width)
}

/// [`search_field`] with a fixed `id`, for a field whose place in its row
/// changes with what is drawn before it: it keeps the keyboard focus.
pub fn search_field_as(ui: &mut egui::Ui, id: Option<egui::Id>, text: &mut String, hint: &str, width: f32) -> egui::Response {
    let mut edit = egui::TextEdit::singleline(text)
        .hint_text(hint)
        .desired_width(width);
    if let Some(id) = id {
        edit = edit.id(id);
    }
    let room = egui::Margin { left: 30, right: 8, ..textbox::margin(ui) };
    let resp = ui.add(textbox::TextBox::new(edit).margin(room));
    let color = ui.visuals().weak_text_color();
    let c = egui::pos2(resp.rect.left() + 15.0, resp.rect.center().y);
    crate::icons::paint_sized(ui.painter(), c, crate::icons::Icon::Find, color, 13.0);
    resp
}

//! Shared calendar geometry for Calendar, Tasks and Plan.

use chrono::{Datelike, NaiveDate};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind};

use crate::theme::{self, Palette};
use crate::widgets;

pub const WEEK_HEADER: f32 = 56.0;
pub const MONTH_HEADER: f32 = 28.0;
pub const INSET: f32 = 4.0;
pub const CHIP_H: f32 = 20.0;
const ROW_GAP: f32 = 2.0;
const DATE_HEIGHT: f32 = 30.0;
/// Below this width a completion ring and an ellipsis would fill the row.
pub const TASK_LABEL_WIDTH: f32 = 48.0;

pub fn ring_center(r: Rect) -> egui::Pos2 {
    if r.width() < TASK_LABEL_WIDTH { r.center() } else { r.left_center() + vec2(10.0, 0.0) }
}

/// Leave a legible initial in very narrow columns. Hover still shows the full event.
pub fn event_initial(p: &egui::Painter, r: Rect, title: &str, color: Color32) {
    if r.width() >= 18.0 {
        if let Some(c) = title.trim_start().chars().next() {
            p.text(r.center(), Align2::CENTER_CENTER, c, theme::bold(12.0), color);
        }
    }
}

/// Inset the colour stripe so it follows the block's corners without
/// protruding when the user changes the corner setting.
pub fn accent_stripe(p: &egui::Painter, rect: Rect, color: Color32) {
    let edge = Rect::from_min_max(rect.min + egui::vec2(3.0, 4.0), egui::pos2(rect.left() + 5.0, rect.bottom() - 4.0));
    if rect.width() >= 8.0 {
        p.rect_filled(edge, theme::radius().min(1.0), color);
    }
}

/// The two labels have separate baselines, leaving space around today's disc.
pub fn weekday(ui: &egui::Ui, rect: Rect, name: &str, date: NaiveDate, today: NaiveDate, pal: &Palette) {
    let p = ui.painter();
    let current = date == today;
    let center = rect.center();
    let label = if current { pal.accent } else { pal.muted };
    p.text(center - vec2(0.0, 15.0), Align2::CENTER_CENTER, name, FontId::proportional(11.5), label);
    let number = center + vec2(0.0, 9.0);
    let color = if current {
        p.circle_filled(number, 13.0, pal.accent);
        widgets::contrast_text(pal.accent)
    } else {
        ui.visuals().text_color()
    };
    p.text(number, Align2::CENTER_CENTER, date.day().to_string(), FontId::proportional(16.0), color);
}

/// Keep the count inside its own column even when a week is only 300 points wide.
pub fn more_label(p: &egui::Painter, rect: Rect, count: usize, color: Color32) {
    let text = if rect.width() < 68.0 { format!("+{count}") } else { format!("+{count} more") };
    let galley = p.layout_no_wrap(text, FontId::proportional(11.5), color);
    if galley.size().x + 6.0 > rect.width() {
        p.circle_filled(rect.center(), 2.0, color);
    } else {
        p.galley(rect.left_center() + vec2(4.0, -galley.size().y / 2.0), galley, color);
    }
}

/// One cell's date and stack of entries. Overflow gets its own reserved row.
pub struct MonthCell {
    pub shown: usize,
    pub more_clicked: bool,
    rect: Rect,
    top: f32,
}

impl MonthCell {
    pub fn row(&self, k: usize) -> Rect {
        let at = pos2(self.rect.left() + INSET, self.top + k as f32 * (CHIP_H + ROW_GAP));
        Rect::from_min_size(at, vec2(self.rect.width() - INSET * 2.0, CHIP_H))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(ui: &mut egui::Ui, rect: Rect, date: NaiveDate, today: NaiveDate, in_month: bool, n: usize, id: egui::Id, pal: &Palette) -> Self {
        let p = ui.painter().clone();
        let text = ui.visuals().text_color();
        let current = date == today;
        let color = if current {
            widgets::contrast_text(pal.accent)
        } else if in_month {
            text
        } else {
            pal.muted.gamma_multiply(0.7)
        };
        let label = if date.day() == 1 && rect.width() >= 80.0 { date.format("%b %-d").to_string() } else { date.day().to_string() };
        let font = if current { theme::bold(12.5) } else { FontId::proportional(12.5) };
        let number = p.layout_no_wrap(label, font, color);
        let center_y = rect.top() + DATE_HEIGHT.min(rect.height()) / 2.0;
        let badge = Rect::from_center_size(pos2(rect.left() + 10.0 + number.size().x / 2.0, center_y), number.size() + vec2(8.0, 4.0));
        if current {
            p.rect_filled(badge, theme::radius(), pal.accent);
        }
        p.galley(badge.center() - number.size() / 2.0, number, color);

        let top = rect.top() + DATE_HEIGHT;
        let slots = ((rect.bottom() - INSET - top + ROW_GAP) / (CHIP_H + ROW_GAP)).floor().max(0.0) as usize;
        let shown = if n <= slots { n } else { slots.saturating_sub(1) };
        let mut cell = Self { rect, top, shown, more_clicked: false };
        if n > shown {
            let label = if slots == 0 {
                let right = rect.right() - INSET;
                let left = badge.right().min(right - 4.0);
                Rect::from_min_max(pos2(left, badge.top()), pos2(right, badge.bottom()))
            } else {
                cell.row(shown)
            };
            // Keep the click target usable even when the count shrinks to a dot.
            let mut hit = label;
            hit.min.x = hit.left().min(hit.right() - 18.0).max(rect.left());
            let resp = ui.interact(hit, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.hovered() {
                p.rect_filled(label, theme::radius(), ui.visuals().widgets.hovered.weak_bg_fill);
            }
            more_label(&p, label, n - shown, if resp.hovered() { text } else { pal.muted });
            cell.more_clicked = resp.on_hover_text("Show everything on this day").clicked();
        }
        cell
    }
}

pub fn month_lines(p: &egui::Painter, grid: Rect, selected: Option<Rect>, pal: &Palette) {
    let line = theme::divider(pal.border);
    for c in 1..7 {
        p.vline(grid.left() + c as f32 * grid.width() / 7.0, grid.y_range(), line);
    }
    for r in 1..6 {
        p.hline(grid.x_range(), grid.top() + r as f32 * grid.height() / 6.0, line);
    }
    p.rect_stroke(grid, theme::radius(), Stroke::new(1.0, pal.border), StrokeKind::Inside);
    if let Some(r) = selected {
        p.rect_stroke(r.shrink(1.0), theme::radius(), Stroke::new(1.5, pal.accent), StrokeKind::Inside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_rows_leave_space_for_the_date_and_overflow() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let pal = theme::palette(ui, &Default::default());
            for (height, n, shown) in [(28, 1, 0), (50, 3, 0), (54, 1, 1), (75, 2, 0), (76, 2, 2), (76, 30, 1), (98, 4, 2)] {
                let r = Rect::from_min_size(pos2(20.0, 50.0), vec2(90.0, height as f32));
                let id = egui::Id::new((height, n));
                let cell = MonthCell::new(ui, r, date, date, true, n, id, &pal);
                assert_eq!(cell.shown, shown);
                if height >= 54 {
                    let last = cell.row(if n > shown { shown } else { shown - 1 });
                    assert_eq!(last.left() - r.left(), INSET);
                    assert_eq!(r.right() - last.right(), INSET);
                    assert!(last.bottom() <= r.bottom() - INSET);
                    assert!(cell.row(0).top() >= r.top() + DATE_HEIGHT);
                }
            }
        });
    }
}

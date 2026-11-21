//! Small reusable widgets and formatting helpers shared by all views.

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime};
use eframe::egui::{self, Color32, RichText};

use crate::model::{Priority, Task, TaskStore};
use crate::theme::{self, Palette};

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

pub fn friendly_time(t: NaiveTime) -> String {
    use chrono::Timelike;
    if t.minute() == 0 { t.format("%-I%P").to_string() } else { t.format("%-I:%M%P").to_string() }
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
    let rt = RichText::new(text).small().color(color);
    egui::Frame::new()
        .fill(color.gamma_multiply(0.15))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(6, 1))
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
    // Minimal placeholder implementation; replaced by the full calendar popup.
    let _ = week_starts_monday;
    let label = value.map(|d| friendly_date(d, today)).unwrap_or_else(|| "Set date".into());
    let mut changed = false;
    ui.push_id(id_salt, |ui| {
        ui.menu_button(label, |ui| {
            if ui.button("Today").clicked() {
                *value = Some(today);
                changed = true;
                ui.close();
            }
            if ui.button("Tomorrow").clicked() {
                *value = Some(today.succ_opt().unwrap_or(today));
                changed = true;
                ui.close();
            }
            if ui.button("Clear").clicked() {
                *value = None;
                changed = true;
                ui.close();
            }
        });
    });
    changed
}

/// Compact time editor (hour:minute) with a "no time" state.
/// Returns `true` when changed.
pub fn time_picker(ui: &mut egui::Ui, id_salt: impl std::hash::Hash + std::fmt::Debug, value: &mut Option<NaiveTime>) -> bool {
    use chrono::Timelike;
    let mut changed = false;
    ui.push_id(id_salt, |ui| {
        ui.horizontal(|ui| {
            let mut has = value.is_some();
            if ui.checkbox(&mut has, "").changed() {
                *value = if has { Some(NaiveTime::from_hms_opt(9, 0, 0).unwrap()) } else { None };
                changed = true;
            }
            if let Some(t) = value.as_mut() {
                let mut h = t.hour();
                let mut m = t.minute();
                let rh = ui.add(egui::DragValue::new(&mut h).range(0..=23).custom_formatter(|v, _| format!("{v:02}")));
                ui.label(":");
                let rm = ui.add(
                    egui::DragValue::new(&mut m).range(0..=59).speed(0.5).custom_formatter(|v, _| format!("{v:02}")),
                );
                if rh.changed() || rm.changed() {
                    if let Some(nt) = NaiveTime::from_hms_opt(h, m, 0) {
                        *t = nt;
                        changed = true;
                    }
                }
            } else {
                ui.weak("No time");
            }
        });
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
}

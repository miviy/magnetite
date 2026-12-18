//! Archive browser. Rebuild the filtered index only when the controls change,
//! and lay out just the visible rows, even for a very large archive.
use std::collections::HashSet;

use chrono::NaiveDate;
use eframe::egui::{self, Align, Layout, RichText};

use super::{controls, temp_id, ARCHIVE_ID};
use crate::archive::{self, Key, Kind, Report, Row};
use crate::icons::{self, Icon};
use crate::model::contains_ci;
use crate::state::AppState;
use crate::widgets;

#[derive(Clone, Default, PartialEq)]
struct Filter {
    kind: Option<Kind>,
    query: String,
    from: Option<NaiveDate>,
    through: Option<NaiveDate>,
}

impl Filter {
    fn dated(&self) -> bool { self.from.is_some() || self.through.is_some() }

    fn invalid(&self) -> bool {
        matches!((self.from, self.through), (Some(a), Some(b)) if a > b)
    }

    fn includes(&self, date: Option<NaiveDate>) -> bool {
        !self.dated() || date.is_some_and(|d| self.from.is_none_or(|a| d >= a) && self.through.is_none_or(|b| d <= b))
    }
}

#[derive(Clone, Default)]
pub(super) struct View {
    active: bool,
    filter: Filter,
    rows: Vec<Row>,
    matches: Vec<usize>,
    checked: HashSet<usize>,
    confirm: Vec<Key>,
    message: Option<String>,
    report: Report,
}

impl View {
    fn reload(&mut self, st: &AppState) {
        self.message = None;
        (self.rows, self.report) = archive::browse(st, !self.active);
        self.refilter();
    }

    fn refilter(&mut self) {
        self.checked.clear();
        self.confirm.clear();
        self.matches.clear();
        let f = &self.filter;
        let query = f.query.trim().to_lowercase();
        // A cross-type date range must not sweep in older children just
        // because their parent was created within the requested range.
        let mut excluded = HashSet::new();
        if f.dated() && f.kind.is_none() {
            for row in &self.rows {
                if !f.includes(row.created) {
                    if let Some(id) = row.parent {
                        let kind = if row.key.kind() == Kind::Tasks { Kind::Lists } else { Kind::Calendars };
                        excluded.insert(Key::Active(kind, id));
                    }
                }
            }
        }
        for (i, r) in self.rows.iter().enumerate() {
            if excluded.contains(&r.key) { continue; }
            if f.kind.is_some_and(|kind| kind != r.key.kind()) || !f.includes(r.created) { continue; }
            if !contains_ci(&r.title, &query) && !contains_ci(&r.detail, &query) { continue; }
            self.matches.push(i);
        }
    }

    fn apply(&mut self, st: &mut AppState, keys: &[Key], reopen: bool) {
        let result = archive::run(st, keys, !self.active, reopen);
        self.reload(st);
        self.message = Some(result.summary(!self.active));
        self.report.warnings.extend(result.warnings);
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, st: &AppState) {
        let active = self.active;
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.active, false, "Archived");
            ui.selectable_value(&mut self.active, true, "Active");
            ui.separator();
            refresh = ui.button("Refresh").clicked();
            if icons::labeled_button(ui, Icon::Folder, "Show folder").clicked() {
                let result = archive::prepare(&st.storage).and_then(|_| {
                    crate::reminders::open_in_file_manager(&st.storage.root.join(crate::storage::ARCHIVE_DIR))
                });
                if let Err(e) = result { self.report.warnings = vec![format!("Could not open the archive folder: {e}")]; }
            }
        });
        if refresh || self.active != active { self.reload(st); }
        let before = self.filter.clone();
        let f = &mut self.filter;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("archive_kind").width(116.0)
                .selected_text(f.kind.map_or("All types", Kind::label)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut f.kind, None, "All types");
                    for kind in Kind::ALL { ui.selectable_value(&mut f.kind, Some(kind), kind.label()); }
                });
            widgets::search_field(ui, &mut f.query, "Search names and paths", (ui.available_width() - 40.0).max(100.0));
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Created");
            for (label, date) in [("From", &mut f.from), ("Through", &mut f.through)] {
                let text = date.map_or_else(|| label.to_owned(), |d| format!("{label} {d}"));
                widgets::date_picker_labeled(ui, label, &text, date, st.today, st.settings.week_starts_monday);
            }
            if *f != Filter::default() && ui.button("Clear filters").clicked() { *f = Filter::default(); }
        });
        if f.invalid() {
            controls::warning(ui, "The end date must be on or after the start date.");
        } else if f.dated() {
            controls::muted(ui, "Both dates are included. Items with unknown creation dates are hidden.");
        }
        if self.filter != before { self.refilter(); }
    }

    fn actions(&mut self, ui: &mut egui::Ui, st: &mut AppState) {
        let verb = if self.active { "Archive" } else { "Restore" };
        let n = self.matches.len();
        if !self.confirm.is_empty() {
            controls::card(ui, |ui| {
                let count = self.confirm.len();
                ui.strong(format!("{verb} {count} item{}?", if count == 1 { "" } else { "s" }));
                if self.confirm.iter().any(|k| matches!(k.kind(), Kind::Calendars | Kind::Lists)) {
                    ui.label("Lists and calendars include all their contents, even those outside the filters. Subscriptions pause while archived and resume on restore.");
                }
                if self.active { ui.label("You can restore these items from the Archived tab."); }
                else { ui.label("Conflicting files will stay in the archive."); }
                ui.horizontal(|ui| {
                    if controls::primary_button(ui, &format!("Confirm {}", verb.to_lowercase())).clicked() {
                        let keys = std::mem::take(&mut self.confirm);
                        self.apply(st, &keys, false);
                    }
                    if controls::button(ui, "Cancel").clicked() { self.confirm.clear(); }
                });
            });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let suffix = if !self.checked.is_empty() { "selected" }
                else if self.filter == Filter::default() { "all" } else { "matching" };
            let label = format!("{verb} {suffix}");
            if ui.add_enabled(n > 0, egui::Button::new(label).min_size(egui::vec2(0.0, controls::ROW_H))).clicked() {
                let selected = self.matches.iter().filter(|i| self.checked.is_empty() || self.checked.contains(*i)).map(|&i| &self.rows[i]);
                self.confirm = selected.map(|r| r.key.clone()).collect();
            }
            if self.checked.is_empty() {
                controls::muted(ui, &format!("{n} {}", if n == 1 { "item" } else { "items" }));
            } else if ui.button(format!("Clear selection ({})", self.checked.len())).clicked() {
                self.checked.clear();
            }
        });
    }

    fn list(&mut self, ui: &mut egui::Ui, st: &mut AppState) {
        if self.matches.is_empty() {
            let text = if self.filter != Filter::default() { "No matching items. Try clearing the filters." }
                else if self.active { "Nothing to archive." }
                else { "Your archive is empty. Choose Active to archive items." };
            controls::card(ui, |ui| { ui.label(text); });
            return;
        }
        let mut action = None;
        let height = 2.0 * ui.text_style_height(&egui::TextStyle::Body) + 14.0;
        controls::card(ui, |ui| {
            egui::ScrollArea::vertical().id_salt(("archive_rows", self.active))
                .max_height(338.0).auto_shrink([false, true])
                .show_rows(ui, height, self.matches.len(), |ui, range| {
                    for &i in &self.matches[range] {
                        let row = &self.rows[i];
                        ui.push_id(i, |ui| {
                            let mut checked = self.checked.contains(&i);
                            let size = egui::vec2(ui.available_width(), height);
                            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                                if ui.button(if self.active { "Archive" } else { "Restore" }).clicked() {
                                    action = Some((row.key.clone(), false));
                                }
                                if row.reopen && ui.available_width() > 230.0 && ui.button("Reopen").on_hover_text("Restore as a task to do").clicked() {
                                    action = Some((row.key.clone(), true));
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    if ui.checkbox(&mut checked, "").on_hover_text("Select for bulk action").changed() {
                                        if checked { self.checked.insert(i); } else { self.checked.remove(&i); }
                                    }
                                    ui.vertical(|ui| {
                                        ui.set_max_width(ui.available_width());
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        let date = row.created.map_or_else(|| "unknown".to_owned(), |d| d.to_string());
                                        let subtitle = format!("{} · Created {date} · {}", row.key.kind().label(), row.detail);
                                        ui.add(egui::Label::new(RichText::new(&row.title).strong()).truncate()).on_hover_text(&row.title);
                                        ui.add(egui::Label::new(RichText::new(&subtitle).weak().small()).truncate()).on_hover_text(subtitle);
                                    });
                                });
                            });
                        });
                    }
                });
        });
        if let Some((key, reopen)) = action {
            if matches!(key.kind(), Kind::Calendars | Kind::Lists) { self.confirm = vec![key]; }
            else { self.apply(st, &[key], reopen); }
        }
    }
}

pub(super) fn page(ui: &mut egui::Ui, st: &mut AppState) {
    let id = temp_id(ARCHIVE_ID);
    let mut view = ui.data_mut(|d| d.remove_temp::<View>(id)).unwrap_or_else(|| {
        let mut view = View::default();
        view.reload(st);
        view
    });
    view.toolbar(ui, st);
    ui.add_space(2.0);
    if let Some(text) = &view.message { ui.label(RichText::new(text).strong()); }
    for warning in &view.report.warnings { controls::warning(ui, warning); }
    view.actions(ui, st);
    ui.add_enabled_ui(view.confirm.is_empty(), |ui| view.list(ui, st));
    if view.active {
        controls::muted(ui, "Archive a list or calendar with all its contents. Repeating events move as a series. Subscription events move with their calendar.");
    }
    ui.data_mut(|d| d.insert_temp(id, view));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;

    #[test]
    fn dates_include_both_boundaries_and_skip_unknowns_and_unrelated_children() {
        let root = std::env::temp_dir().join(format!("magnetite-archive-range-{}", std::process::id()));
        let mut st = AppState::new(Storage::new(root.clone()));
        let day = |n| NaiveDate::from_ymd_opt(2026, 2, n).unwrap();
        let list = st.store.inbox_id();
        st.store.list_mut(list).unwrap().created = day(3).and_hms_opt(0, 0, 0);
        for n in 1..=5 {
            let id = st.store.add_task(list, &format!("Task {n}"));
            st.store.task_mut(id).unwrap().created = day(n).and_hms_opt(23, 59, 59).unwrap();
        }
        for calendar in &mut st.events.calendars { calendar.created = None; }
        let mut view = View { active: true, ..View::default() };
        view.filter.from = Some(day(2));
        view.filter.through = Some(day(4));
        view.reload(&st);
        let shown: Vec<_> = view.matches.iter().map(|&i| view.rows[i].title.as_str()).collect();
        assert_eq!(shown, ["Task 2", "Task 3", "Task 4"]);
        view.filter.from = Some(day(5));
        view.refilter();
        assert!(view.filter.invalid() && view.matches.is_empty());
        view.filter.through = None;
        view.refilter();
        assert_eq!(view.matches.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }
}

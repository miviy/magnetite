//! The History section of the task and event panels: when each earlier
//! version was kept, what it would change back, Preview, Restore and Delete.

use chrono::{NaiveDate, NaiveDateTime};
use eframe::egui::{self, Margin, RichText};

use crate::history::log::{Loaded, Versioned};
use crate::history::when_label;
use crate::icons::{self, Icon};
use crate::theme::{self, Palette};

/// Kept in the panel's own state, and dropped with it.
#[derive(Clone, Debug, Default)]
pub struct Section {
    pub open: bool,
    /// Which version's preview is open. By its time, not its place: a save
    /// can add a newer one above it.
    expanded: Option<NaiveDateTime>,
    /// Just opened: scroll it into view.
    reveal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The version at this index of the loaded history.
    Restore(usize),
    Clear,
}

impl Section {
    /// The panel's History button.
    pub fn button(&mut self, ui: &mut egui::Ui, noun: &str) {
        let tip = format!("See and restore earlier versions of this {noun}");
        if icons::labeled_button(ui, Icon::History, "History").on_hover_text(tip).clicked() {
            *self = Self { open: !self.open, expanded: None, reveal: !self.open };
        }
    }

    /// `fields` lists what differs between a version and `now`; `value` is
    /// how such a field read in the version.
    #[allow(clippy::too_many_arguments)]
    pub fn show<T: Versioned, F: Copy>(
        &mut self,
        ui: &mut egui::Ui,
        pal: &Palette,
        today: NaiveDate,
        loaded: Option<&Loaded<T>>,
        now: &T,
        fields: impl Fn(&T, &T) -> Vec<F>,
        label: impl Fn(F) -> &'static str,
        value: impl Fn(&T, F) -> String,
    ) -> Option<Ask> {
        let noun = T::NAME;
        let mut ask = None;
        let header = ui.horizontal(|ui| {
            ui.label(RichText::new("History").font(theme::bold(14.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::small_button(ui, Icon::Close, pal.muted, "Hide history").clicked() {
                    self.open = false;
                }
            });
        });
        if std::mem::take(&mut self.reveal) {
            header.response.scroll_to_me(Some(egui::Align::Min));
        }
        let versions = match loaded? {
            Ok(versions) => versions,
            Err(e) => {
                ui.colored_label(pal.danger, format!("Could not read the history: {e}"));
                return None;
            }
        };
        if versions.is_empty() {
            let text = format!("No earlier versions yet. When you change this {noun}, what it was before is kept here. While you keep typing, a version is kept about every 10 minutes.");
            ui.label(RichText::new(text).small().color(pal.muted));
            return None;
        }
        for (i, version) in versions.iter().enumerate() {
            let changed = fields(&version.item, now);
            let expanded = self.expanded == Some(version.at);
            egui::Frame::new().fill(pal.card).corner_radius(theme::radius()).inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(when_label(version.at, today)).strong()).truncate());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let restore = ui.add_enabled(!changed.is_empty(), egui::Button::new("Restore").small());
                        if restore.on_hover_text("Bring back these details. The current ones are kept as a version.").clicked() {
                            ask = Some(Ask::Restore(i));
                        }
                        let text = if expanded { "Hide" } else { "Preview" };
                        let preview = ui.add_enabled(!changed.is_empty(), egui::Button::new(text).small());
                        if preview.on_hover_text("Show what this version had").clicked() {
                            self.expanded = if expanded { None } else { Some(version.at) };
                        }
                    });
                });
                let summary = if changed.is_empty() { "Same as now".to_owned() } else { changed.iter().map(|&f| label(f)).collect::<Vec<_>>().join(" \u{b7} ") };
                ui.label(RichText::new(summary).small().color(pal.muted));
                if expanded {
                    for &field in &changed {
                        super::detail::prop_row(ui, label(field), "Its value in this version", pal.muted, |ui| {
                            ui.add(egui::Label::new(value(&version.item, field)).wrap().selectable(true));
                        });
                    }
                }
            });
            ui.add_space(4.0);
        }
        let delete = egui::Button::new(RichText::new("Delete versions\u{2026}").color(pal.danger));
        if ui.add(delete).on_hover_text(format!("Permanently delete this {noun}'s earlier versions")).clicked() {
            ask = Some(Ask::Clear);
        }
        ask
    }
}

/// "Fri, Dec 4", with the year when it isn't this one. Out of context a
/// weekday alone is ambiguous: always the full date.
pub fn date_label(day: NaiveDate, today: NaiveDate) -> String {
    use chrono::Datelike;
    if day.year() == today.year() { day.format("%a, %b %-d").to_string() } else { day.format("%a, %b %-d, %Y").to_string() }
}

/// What the confirmation before deleting versions says.
pub fn confirm_clear(noun: &str, action: crate::state::ConfirmAction) -> crate::state::Confirm {
    crate::state::Confirm {
        title: "Delete earlier versions?".into(),
        message: format!("This {noun}'s earlier versions will be permanently deleted. The {noun} itself stays as it is. This can't be undone."),
        confirm_label: "Delete versions".into(),
        action,
    }
}

/// The toast after a restore.
pub fn restored_text(at: NaiveDateTime, today: NaiveDate) -> String {
    format!("Restored the version from {}. The details it replaced are in the history.", when_label(at, today))
}

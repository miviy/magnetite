//! Match ranges are byte indices in the original UTF-8 text. Convert a range
//! to character indices only when handing the selection back to TextEdit.
use crate::icons::{self, Icon};
use crate::notes::{images::links::Edit, markdown, store::hash_str};
use eframe::egui::{self, Key};
use std::ops::Range;

#[derive(Default)]
pub(super) struct FindBar {
    pub open: bool,
    pub query: String,
    replacement: String,
    focus: bool,
    /// Count only matches formatted editing shows (not markup).
    pub visible_only: bool,
    key: Option<(u64, bool)>,
    hits: Vec<Range<usize>>,
    pub(super) active: usize,
}

#[derive(Default)]
pub(super) struct Result {
    pub select: Option<Range<usize>>,
    pub changed: bool,
    /// The replacements made, on the text as it was.
    pub edits: Vec<Edit>,
}

impl FindBar {
    pub fn start(&mut self) {
        self.open = true;
        self.focus = true;
        self.key = None;
    }

    /// How Markdown is read changed: look for the matches again.
    pub(super) fn read_again(&mut self) {
        self.key = None;
    }

    fn refresh(&mut self, text: &str) -> bool {
        let key = (hash_str(text), self.visible_only);
        if self.key == Some(key) {
            return false;
        }
        self.hits = if self.visible_only {
            markdown::rich::visible_matches(text, &self.query)
        } else {
            markdown::matches(text, &self.query)
        };
        self.active = self.active.min(self.hits.len().saturating_sub(1));
        self.key = Some(key);
        true
    }

    /// The matches (byte ranges) as of the last time the bar was shown.
    pub fn hits(&self) -> &[Range<usize>] {
        &self.hits
    }

    fn selected(&self, text: &str) -> Option<Range<usize>> {
        let hit = self.hits.get(self.active)?;
        let start = text[..hit.start].chars().count();
        Some(start..start + text[hit.clone()].chars().count())
    }

    fn step(&mut self, forward: bool) {
        let n = self.hits.len();
        if n == 0 {
            return;
        }
        self.active = if forward {
            (self.active + 1) % n
        } else {
            (self.active + n - 1) % n
        };
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        text: &mut String,
        checkpoint: impl FnOnce(&str),
    ) -> Result {
        let mut result = Result::default();
        let mut replace_all = false;
        let mut replace = false;
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            // Wrap the whole replacement group, never a single button. Both
            // fields keep the same width as the number of matches changes.
            let width = ui.available_width();
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 6.0);
            let stacked = width < 640.0;
            let field_width = (if stacked { width - 182.0 } else { (width - 364.0) / 2.0 }).clamp(104.0, 320.0);
            let close = |ui: &mut egui::Ui| icons::button(ui, Icon::Close, false, "Close find (Esc)").clicked();
            ui.set_row_height(30.0);
            let field = crate::widgets::search_field(ui, &mut self.query, "Find in note", field_width);
            if std::mem::take(&mut self.focus) {
                field.request_focus();
            }
            if field.changed() {
                self.active = 0;
                self.key = None;
            }
            if self.refresh(text) && field.has_focus() {
                result.select = self.selected(text);
            }
            let n = self.hits.len();
            let label = if n == 0 {
                "0 matches".to_owned()
            } else {
                format!("{} of {n}", self.active + 1)
            };
            let count = egui::Label::new(egui::RichText::new(&label).small().weak()).truncate();
            ui.add_sized([80.0, icons::BUTTON_H], count).on_hover_text(label);
            // A single-line TextEdit surrenders focus on Enter. Restore it
            // after navigating so repeated Enter continues through matches.
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let (previous, next) = ui.add_enabled_ui(n > 0, |ui| {
                let previous = icons::button(ui, Icon::ArrowUp, false, "Previous match (Shift+Enter)");
                let next = icons::button(ui, Icon::ArrowDown, false, "Next match (Enter)");
                (previous.clicked(), next.clicked())
            }).inner;
            let back = previous || (enter && ui.input(|i| i.modifiers.shift));
            let forward = next || (enter && !back);
            if back || forward {
                self.step(!back);
                result.select = self.selected(text);
                if enter {
                    field.request_focus();
                }
            }
            if stacked {
                if close(ui) {
                    self.open = false;
                }
                ui.end_row();
                ui.set_row_height(30.0);
            } else {
                ui.add_space(8.0);
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.replacement)
                    .id_salt("replace_in_note")
                    .hint_text("Replace with")
                    .margin(egui::Margin::symmetric(10, 5))
                    .desired_width(field_width),
            );
            replace = ui
                .add_enabled(n > 0, egui::Button::new("Replace"))
                .clicked();
            replace_all = ui
                .add_enabled(n > 0, egui::Button::new("Replace all"))
                .clicked();
            if !stacked && close(ui) {
                self.open = false;
            }
        });
        if replace || replace_all {
            checkpoint(text);
            result = self.replace(text, replace_all);
        }
        result
    }

    /// Replace the current match, or every match (`all`), in `text`.
    fn replace(&mut self, text: &mut String, all: bool) -> Result {
        let mut result = Result::default();
        if self.visible_only {
            // Formatted editing replaces what the reader sees: the
            // replacement is text, never Markdown.
            let hits: Vec<Range<usize>> =
                if all { self.hits.clone() } else { self.hits.get(self.active).cloned().into_iter().collect() };
            let (replaced, ends, edits) = markdown::rich::replace_visible(text, &hits, &self.replacement);
            result.changed = replaced != *text;
            result.edits = edits;
            *text = replaced;
            self.key = None;
            self.refresh(text);
            if !all {
                let next = ends.first().copied().flatten().unwrap_or(0);
                self.active = self.hits.iter().position(|h| h.start >= next).unwrap_or(0);
            }
        } else if all {
            // Build once to avoid repeatedly shifting the tail of a long
            // note when many scattered matches change length.
            let mut replaced = String::with_capacity(text.len());
            let mut from = 0;
            for hit in &self.hits {
                replaced.push_str(&text[from..hit.start]);
                replaced.push_str(&self.replacement);
                from = hit.end;
                result.edits.push(Edit { range: hit.clone(), text: self.replacement.clone() });
            }
            replaced.push_str(&text[from..]);
            result.changed = replaced != *text;
            *text = replaced;
        } else if let Some(hit) = self.hits.get(self.active).cloned() {
            result.changed = text[hit.clone()] != self.replacement;
            result.edits.push(Edit { range: hit.clone(), text: self.replacement.clone() });
            let next = hit.start + self.replacement.len();
            text.replace_range(hit, &self.replacement);
            self.key = None;
            self.refresh(text);
            self.active = self.hits.iter().position(|h| h.start >= next).unwrap_or(0);
        }
        self.refresh(text);
        result.select = self.selected(text);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_and_replace_fit_in_one_or_two_rows_at_every_density() {
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::theme::builtin_fonts());
        let mut text = "match ".repeat(10_000);
        let mut bar = FindBar { query: "match".into(), ..FindBar::default() };
        for density in crate::theme::Density::ALL {
            let settings = crate::model::Settings { density: density.id().to_owned(), ..Default::default() };
            crate::theme::apply(&ctx, &settings);
            for width in [crate::split::MIN_PANE - 32.0, 318.0, 565.0, 640.0, 800.0] {
                let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 400.0)));
                let _ = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
                    bar.show(ui, &mut text, |_| panic!("unexpected edit"));
                    let size = ui.min_size();
                    let limit = if width < 640.0 { 84.0 } else { 46.0 };
                    assert!(size.x <= width + 1.0 && size.y <= limit, "{density:?} at {width}: {size:?}");
                });
            }
        }
    }

    #[test]
    fn replacements_report_each_edit_on_the_text_as_it_was() {
        let mut bar = FindBar { query: "foo".into(), replacement: "barbaz".into(), ..FindBar::default() };
        let mut text = "foo![i](i.png)foo".to_owned();
        bar.refresh(&text);
        let result = bar.replace(&mut text, true);
        assert_eq!(text, "barbaz![i](i.png)barbaz");
        assert!(result.changed);
        assert_eq!(result.edits.iter().map(|e| e.range.clone()).collect::<Vec<_>>(), [0..3, 14..17]);
        let mut text = "foo foo".to_owned();
        bar.key = None;
        bar.refresh(&text);
        let result = bar.replace(&mut text, false);
        assert_eq!((text.as_str(), result.edits.len()), ("barbaz foo", 1));
    }
}

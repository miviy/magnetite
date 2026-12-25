//! Match ranges are byte indices in the original UTF-8 text. Convert a range
//! to character indices only when handing the selection back to TextEdit.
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
        ui.horizontal_wrapped(|ui| {
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Find in note")
                    .desired_width(140.0),
            );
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
            ui.label(label);
            // A single-line TextEdit surrenders focus on Enter. Restore it
            // after navigating so repeated Enter continues through matches.
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let back = ui
                .add_enabled(n > 0, egui::Button::new("Previous"))
                .clicked()
                || (enter && ui.input(|i| i.modifiers.shift));
            let forward =
                ui.add_enabled(n > 0, egui::Button::new("Next")).clicked() || (enter && !back);
            if back || forward {
                self.step(!back);
                result.select = self.selected(text);
                if enter {
                    field.request_focus();
                }
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.replacement)
                    .hint_text("Replace with")
                    .desired_width(120.0),
            );
            replace = ui
                .add_enabled(n > 0, egui::Button::new("Replace"))
                .clicked();
            replace_all = ui
                .add_enabled(n > 0, egui::Button::new("Replace all"))
                .clicked();
            if ui
                .button("Close")
                .on_hover_text("Close find (Esc)")
                .clicked()
            {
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

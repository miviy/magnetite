//! The list a code block's language is picked from: every language code can
//! be coloured in, the note's own first, found by typing a name, an
//! extension or an abbreviation. Any other name can be written too, as the
//! note may be read by an app that knows it.
use eframe::egui::{self, vec2, Align, Align2, FontId, Key, Modifiers, Order, Pos2, Rect, Sense};

use crate::{
    icons::{self, Icon},
    model::Settings,
    notes::syntax::{self, Language},
    theme, widgets,
};

const WIDTH: f32 = 236.0;
const ROW_H: f32 = 26.0;
/// Rows shown at once.
const ROWS: usize = 9;

pub(super) struct Picker {
    /// The code block it is for.
    pub block: usize,
    /// What it opens under; clicking that again closes it.
    button: Rect,
    typed: String,
    /// The row Enter picks.
    at: usize,
    /// Just opened: takes the keyboard.
    fresh: bool,
}

/// What a frame of the list came to.
#[derive(Debug, PartialEq)]
pub(super) enum Picked {
    Nothing,
    Closed,
    /// The name to write after the fence; empty for plain text.
    Language(String),
}

/// A row: the name written after the fence and what it is shown as.
#[derive(Debug, PartialEq)]
struct Row {
    name: String,
    label: String,
}

/// The rows for what is typed. `used`: the languages in the note.
fn rows(typed: &str, used: &[&'static Language]) -> Vec<Row> {
    let typed = typed.trim();
    let row = |l: &Language| Row { name: l.id.to_owned(), label: l.name.to_owned() };
    let plain = || Row { name: String::new(), label: syntax::PLAIN.to_owned() };
    if typed.is_empty() {
        let rest = syntax::search("").into_iter().filter(|l| !used.contains(l)).map(row);
        return used.iter().map(|l| row(l)).chain([plain()]).chain(rest).collect();
    }
    let mut out: Vec<Row> = syntax::search(typed).into_iter().map(row).collect();
    let lower = typed.to_lowercase();
    let text = syntax::PLAIN.to_lowercase();
    if text == lower || text.split(' ').any(|word| word.starts_with(&lower)) {
        // First, unless a language goes by just that name (`tex`).
        out.insert(usize::from(syntax::find(&lower).is_some()), plain());
    }
    // As it would be written after the fence.
    let name = syntax::renamed("", typed);
    if syntax::find(&name).is_none() && !name.is_empty() && out.first().is_none_or(|r| r.label.to_lowercase() != lower) {
        out.push(Row { label: format!("Use \u{201c}{name}\u{201d}"), name });
    }
    out
}

impl Picker {
    pub(super) fn new(block: usize, button: Rect) -> Self {
        Self { block, button, typed: String::new(), at: 0, fresh: true }
    }

    /// Draw the list and take its keys. `info`: what stands after the
    /// block's fence now.
    pub(super) fn show(&mut self, ui: &egui::Ui, id: egui::Id, settings: &Settings, info: &str, used: &[&'static Language]) -> Picked {
        let rows = rows(&self.typed, used);
        let current = syntax::of_block(info).map_or(syntax::named(info), |l| l.id);
        let mut to_row = false;
        if self.fresh {
            // The click that opened it takes the focus from every text box
            // it missed: asked for again once that is over.
            self.fresh = ui.input(|i| i.pointer.any_click());
            if self.fresh {
                ui.ctx().request_repaint();
            }
            self.at = rows.iter().position(|r| r.name == current).unwrap_or(0);
            to_row = true;
            ui.memory_mut(|m| m.request_focus(id.with("typed")));
        }
        let mut picked = Picked::Nothing;
        let last = rows.len().saturating_sub(1);
        self.at = self.at.min(last);
        let was = self.at;
        ui.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                picked = Picked::Closed;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                self.at = if self.at >= last { 0 } else { self.at + 1 };
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                self.at = self.at.checked_sub(1).unwrap_or(last);
            }
            if i.consume_key(Modifiers::NONE, Key::PageDown) {
                self.at = (self.at + ROWS).min(last);
            }
            if i.consume_key(Modifiers::NONE, Key::PageUp) {
                self.at = self.at.saturating_sub(ROWS);
            }
            if i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab) {
                if let Some(row) = rows.get(self.at) {
                    picked = Picked::Language(row.name.clone());
                }
            }
        });
        to_row |= was != self.at;

        let pal = theme::palette(ui, settings);
        let screen = ui.ctx().content_rect().shrink(8.0);
        let height = ROW_H * ROWS as f32 + 48.0;
        let mut pos = Pos2::new(self.button.left(), self.button.bottom() + 4.0);
        if pos.y + height > screen.bottom() && self.button.top() - height - 4.0 >= screen.top() {
            pos.y = self.button.top() - height - 4.0;
        }
        pos.x = pos.x.clamp(screen.left(), (screen.right() - WIDTH).max(screen.left()));
        let moved = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
        let area = egui::Area::new(id).order(Order::Foreground).fixed_pos(pos).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(WIDTH - 12.0);
                let typed = widgets::search_field_as(ui, Some(id.with("typed")), &mut self.typed, "Find a language", ui.available_width());
                if typed.changed() {
                    self.at = 0;
                    to_row = true;
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(ROW_H * ROWS as f32).auto_shrink([false, true]).show(ui, |ui| {
                    for (i, row) in rows.iter().enumerate() {
                        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::CLICK);
                        if r.hovered() && moved {
                            self.at = i;
                        }
                        if r.clicked() {
                            picked = Picked::Language(row.name.clone());
                        }
                        if i == self.at && to_row {
                            ui.scroll_to_rect(rect, Some(Align::Center));
                        }
                        r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, row.name == current, &row.label));
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let painter = ui.painter();
                        if i == self.at {
                            painter.rect_filled(rect, theme::radius(), theme::selected_fill(ui.visuals()));
                        }
                        painter.text(rect.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, &row.label, FontId::proportional(13.5), ui.visuals().text_color());
                        if row.name == current {
                            icons::paint_sized(painter, rect.right_center() - vec2(16.0, 0.0), Icon::Check, pal.accent, 13.0);
                        }
                    }
                });
            });
        });
        let outside = |p: Pos2| !area.response.rect.contains(p) && !self.button.contains(p);
        if picked == Picked::Nothing && ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(outside)) {
            picked = Picked::Closed;
        }
        picked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(typed: &str, used: &[&'static Language]) -> Vec<String> {
        rows(typed, used).into_iter().map(|r| r.label).collect()
    }

    #[test]
    fn the_notes_languages_come_first_and_every_name_can_be_used() {
        let rust = syntax::find("rs").expect("Rust");
        let all = labels("", &[rust]);
        assert_eq!(all[..2], ["Rust", "Plain text"]);
        assert_eq!(all.iter().filter(|l| *l == "Rust").count(), 1);
        assert_eq!(all.len(), syntax::all().len() + 1);
        assert_eq!(labels("py", &[])[0], "Python");
        assert_eq!(labels("plain text", &[]), ["Plain text"]);
        assert_eq!(labels("te", &[])[0], "Plain text");
        assert_eq!(labels("tex", &[])[..2], ["LaTeX", "Plain text"]);
        let own = rows("Klingon `x", &[]);
        assert_eq!(own, [Row { name: "Klingon-x".into(), label: "Use \u{201c}Klingon-x\u{201d}".into() }]);
        // Another name for a language is that language.
        assert!(!labels("golang", &[]).iter().any(|l| l.starts_with("Use")));
        assert!(rows("``", &[]).is_empty());
    }
}

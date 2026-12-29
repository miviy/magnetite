//! The list of notes and headings shown while typing a `[[link]]`.
//!
//! It opens only when typing puts the caret after an unfinished `[[`, so
//! clicking or arrowing through existing links never pops it up. Up / Down
//! choose, Enter or Tab inserts, Escape closes it for that link. The rows
//! sense clicks without taking focus, so the text keeps the caret.
use eframe::egui::{self, Align2, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke};

use crate::icons::{self, Icon};
use crate::notes::links::{LinkIndex, SuggestKind, Suggestion};
use crate::notes::markdown::{self, commands};
use crate::notes::store::NoteStore;
use crate::theme;

/// What the editor needs from the notes around it: where links lead, for
/// suggestions and for marking links that lead nowhere.
#[derive(Clone, Copy)]
pub(crate) struct Links<'a> {
    pub index: &'a LinkIndex,
    pub notes: &'a NoteStore,
}

const ROW_H: f32 = 30.0;
const WIDTH: f32 = 340.0;
const FOOTER_H: f32 = 24.0;
/// Longest text after `[[` still treated as a link being typed.
const MAX_QUERY: usize = 200;

#[derive(Default)]
pub(super) struct LinkPopup {
    /// Char index just after the `[[` being completed, while the list is open.
    start: Option<usize>,
    query: String,
    items: Vec<Suggestion>,
    selected: usize,
    /// The index generation and row limit `items` were built for.
    built: Option<(u64, usize)>,
    /// Escape closed the list for the `[[` ending at this char index.
    dismissed: Option<usize>,
    /// A clicked row, inserted at the start of the next frame (the click
    /// itself arrives after the text has been laid out).
    clicked: Option<usize>,
    /// Where the list was painted last frame.
    rect: Option<Rect>,
    /// The selection `track` last looked at.
    seen: std::ops::Range<usize>,
}

/// A row to insert: the destination to write and whether it names a note to
/// create.
pub(super) struct Pick {
    pub start: usize,
    pub insert: String,
    /// What the link says, when that isn't its destination.
    pub shown: Option<String>,
    pub create: bool,
}

impl Pick {
    /// What goes between the brackets (in a `cell` of a table, where a bar
    /// needs a backslash).
    pub fn markup(&self, cell: bool) -> String {
        match &self.shown {
            Some(label) => format!("{}{}{label}", self.insert, if cell { "\\|" } else { "|" }),
            None => self.insert.clone(),
        }
    }
}

impl LinkPopup {
    /// Char index just after the `[[` being completed, while open.
    pub fn start(&self) -> Option<usize> {
        self.start
    }

    /// The text lost focus to a click that may be on the list: keep it
    /// until the click is seen.
    pub fn awaiting_click(&self, ui: &egui::Ui) -> bool {
        self.start.is_some() && (self.clicked.is_some() || self.pointer_over(ui))
    }

    /// Whether there is a note to pick, which Enter would do.
    pub fn choosing(&self) -> bool {
        self.start.is_some() && !self.items.is_empty()
    }

    pub fn close(&mut self) {
        self.start = None;
        self.clicked = None;
        self.rect = None;
    }

    /// Start over for another line or cell: an Escape and a caret seen in
    /// the last one don't apply to it.
    pub fn reset(&mut self) {
        self.close();
        self.dismissed = None;
        self.seen = 0..0;
    }

    /// Whether the open list takes this key press (see [`Self::keys`]).
    pub fn takes(&self, e: &egui::Event) -> bool {
        let egui::Event::Key { key, pressed: true, modifiers, .. } = e else { return false };
        self.start.is_some()
            && modifiers.is_none()
            && match key {
                Key::Escape => true,
                Key::ArrowDown | Key::ArrowUp | Key::Enter | Key::Tab => !self.items.is_empty(),
                _ => false,
            }
    }

    fn pick(&mut self, i: usize) -> Option<Pick> {
        let start = self.start?;
        let item = self.items.get(i)?;
        let pick = Pick { start, insert: item.insert.clone(), shown: item.shown.clone(), create: item.kind == SuggestKind::Create };
        self.close();
        self.dismissed = None;
        Some(pick)
    }

    /// The keys the open list takes before the text sees them.
    pub fn keys(&mut self, ui: &egui::Ui) -> Option<Pick> {
        self.start?;
        let n = self.items.len();
        let (escape, step, accept) = ui.input_mut(|i| {
            let escape = i.consume_key(Modifiers::NONE, Key::Escape);
            if n == 0 {
                return (escape, 0, false);
            }
            let down = i.consume_key(Modifiers::NONE, Key::ArrowDown);
            let up = i.consume_key(Modifiers::NONE, Key::ArrowUp);
            let accept = i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab);
            (escape, i32::from(down) - i32::from(up), accept)
        });
        if escape {
            self.dismissed = self.start;
            self.close();
            return None;
        }
        if step != 0 {
            self.selected = (self.selected as i32 + step).rem_euclid(n as i32) as usize;
        }
        if accept {
            return self.pick(self.selected);
        }
        None
    }

    /// The row clicked last frame, if any.
    pub fn take_click(&mut self) -> Option<Pick> {
        let i = self.clicked.take()?;
        self.pick(i)
    }

    /// Follow the caret after the text took this frame's input: open on
    /// typing after `[[`, follow the typed text, close when the caret leaves.
    pub fn track(&mut self, text: &str, selection: &std::ops::Range<usize>, typed: bool, links: Links, cur_rel: &str, rows: usize) {
        self.follow(text, text, true, selection, typed, links, cur_rel, rows);
    }

    /// [`Self::track`] for formatted editing: `field` is the visible text of
    /// the line or cell holding the caret (`selection` is in it), `note` the
    /// whole note, for its own headings.
    #[allow(clippy::too_many_arguments)]
    pub fn track_field(&mut self, field: &str, note: &str, selection: &std::ops::Range<usize>, typed: bool, links: Links, cur_rel: &str, rows: usize) {
        self.follow(field, note, false, selection, typed, links, cur_rel, rows);
    }

    #[allow(clippy::too_many_arguments)]
    fn follow(
        &mut self,
        text: &str,
        note: &str,
        source: bool,
        selection: &std::ops::Range<usize>,
        typed: bool,
        links: Links,
        cur_rel: &str,
        rows: usize,
    ) {
        let moved = self.seen != *selection;
        self.seen = selection.clone();
        if !typed && !moved {
            // Nothing to follow; only new suggestions after a rename or rescan.
            if let (Some(_), Some((gen, _))) = (self.start, self.built) {
                if gen != links.index.generation() {
                    links.index.suggest(links.notes, &self.query, cur_rel, note, rows, &mut self.items);
                    self.selected = self.selected.min(self.items.len().saturating_sub(1));
                    self.built = Some((links.index.generation(), rows));
                }
            }
            return;
        }
        if !typed && self.start.is_none() {
            // The caret moved without typing: an Escape no longer applies.
            self.dismissed = None;
            return;
        }
        if !selection.is_empty() {
            self.close();
            return;
        }
        let caret = selection.end;
        let Some(query) = typing_link(text, caret) else {
            self.close();
            self.dismissed = None;
            return;
        };
        let start = caret - query.chars().count();
        if self.start != Some(start) {
            if !typed || self.dismissed == Some(start) || (source && in_code_block(text, caret)) {
                self.close();
                return;
            }
            self.start = Some(start);
            self.selected = 0;
            self.built = None;
        }
        let built = (links.index.generation(), rows);
        if self.built != Some(built) || self.query != query {
            if self.query != query {
                self.selected = 0;
                self.query.clear();
                self.query.push_str(query);
            }
            links.index.suggest(links.notes, query, cur_rel, note, rows, &mut self.items);
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
            self.built = Some(built);
        }
    }

    /// Whether the pointer is over the list painted last frame.
    fn pointer_over(&self, ui: &egui::Ui) -> bool {
        let Some(rect) = self.rect else { return false };
        ui.input(|i| i.pointer.interact_pos().or(i.pointer.hover_pos())).is_some_and(|p| rect.contains(p))
    }

    /// Paint the list under (or above) `anchor`, the `[[` on screen.
    pub fn show(&mut self, ui: &egui::Ui, anchor: Rect, settings: &crate::model::Settings) {
        let Some(start) = self.start else { return };
        let pal = theme::palette(ui, settings);
        let screen = ui.ctx().content_rect().shrink(8.0);
        let width = WIDTH.min(screen.width());
        let rows = self.items.len().max(1) as f32;
        let height = rows * ROW_H + FOOTER_H + 12.0;
        let mut pos = Pos2::new(anchor.left() - 10.0, anchor.bottom() + 4.0);
        if pos.y + height > screen.bottom() && anchor.top() - height - 4.0 >= screen.top() {
            pos.y = anchor.top() - height - 4.0;
        }
        pos.x = pos.x.clamp(screen.left(), (screen.right() - width).max(screen.left()));
        let moved = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
        let area = egui::Area::new(crate::split::id(("link_suggestions", start)))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                    ui.set_width(width - 8.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if self.items.is_empty() {
                        let empty = if self.query.contains('#') {
                            "No matching headings"
                        } else if self.query.trim().is_empty() {
                            "No other notes yet. Type a name to create one."
                        } else {
                            "No matching notes"
                        };
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::hover());
                        ui.painter().text(rect.left_center() + egui::vec2(10.0, 0.0), Align2::LEFT_CENTER, empty, FontId::proportional(13.0), pal.muted);
                    }
                    for i in 0..self.items.len() {
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::CLICK);
                        if resp.hovered() && moved {
                            self.selected = i;
                        }
                        if resp.clicked() {
                            self.selected = i;
                            self.clicked = Some(i);
                        }
                        if ui.is_rect_visible(rect) {
                            paint_row(ui, rect, &self.items[i], i == self.selected, &pal);
                        }
                    }
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), FOOTER_H), Sense::hover());
                    let painter = ui.painter();
                    painter.line_segment(
                        [rect.left_top() + egui::vec2(6.0, 2.0), rect.right_top() + egui::vec2(-6.0, 2.0)],
                        Stroke::new(1.0, pal.border),
                    );
                    let creating = self.items.get(self.selected).is_some_and(|s| s.kind == SuggestKind::Create);
                    let hint = match (self.items.is_empty(), creating) {
                        (true, _) => "Esc to close",
                        (false, true) => "Enter to create and link  \u{b7}  Esc to close",
                        (false, false) => "Enter to link  \u{b7}  Esc to close",
                    };
                    painter.text(rect.left_center() + egui::vec2(10.0, 2.0), Align2::LEFT_CENTER, hint, FontId::proportional(11.5), pal.muted);
                });
            });
        self.rect = Some(area.response.rect);
        if self.clicked.is_some() {
            ui.ctx().request_repaint();
        }
    }
}

fn paint_row(ui: &egui::Ui, rect: Rect, item: &Suggestion, selected: bool, pal: &theme::Palette) {
    let painter = ui.painter();
    let visuals = ui.visuals();
    if selected {
        painter.rect_filled(rect, 5.0, theme::selected_fill(visuals));
    }
    let text = visuals.text_color();
    let (icon, indent, tint) = match item.kind {
        SuggestKind::Note => (Icon::Page, 0.0, pal.muted),
        SuggestKind::Heading(level) => (Icon::Hash, 12.0 * f32::from(level.saturating_sub(1).min(4)), pal.muted),
        SuggestKind::Create => (Icon::Plus, 0.0, pal.accent),
    };
    let x = rect.left() + 10.0 + indent;
    icons::paint_sized(painter, egui::pos2(x + 6.0, rect.center().y), icon, tint, 12.0);
    let label_x = x + 20.0;
    let detail_w = if item.detail.is_empty() { 0.0 } else { (rect.width() * 0.4).min(140.0) };
    let label_w = rect.right() - 8.0 - detail_w - label_x;
    let label_color = if item.kind == SuggestKind::Create { pal.accent } else { text };
    paint_elided(painter, egui::pos2(label_x, rect.center().y), &item.label, FontId::proportional(14.0), label_color, label_w, false);
    if detail_w > 0.0 {
        paint_elided(painter, egui::pos2(rect.right() - 8.0, rect.center().y), &item.detail, FontId::proportional(12.0), pal.muted, detail_w - 8.0, true);
    }
}

/// Paint `text` vertically centred on `pos` (its left end, or its right end
/// when `right`), elided with "…" to fit `max_w`.
fn paint_elided(painter: &egui::Painter, pos: Pos2, text: &str, font: FontId, color: egui::Color32, max_w: f32, right: bool) {
    if max_w < 8.0 || text.is_empty() {
        return;
    }
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), egui::TextFormat::simple(font, color));
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let galley = painter.layout_job(job);
    let x = if right { pos.x - galley.size().x } else { pos.x };
    painter.galley(egui::pos2(x, pos.y - galley.size().y / 2.0), galley, color);
}

/// The text typed after an unfinished `[[` on the caret's line, when the
/// caret (a char index) is in the link's target: no `]]`, `|` or bracket
/// typed since, not escaped, not inside an inline code span.
pub(super) fn typing_link(text: &str, caret: usize) -> Option<&str> {
    let c = commands::byte_at(text, caret);
    let line_start = text[..c].rfind('\n').map_or(0, |i| i + 1);
    let before = &text[line_start..c];
    let at = before.rfind("[[")?;
    let query = &before[at + 2..];
    if query.len() > MAX_QUERY || query.contains(['[', ']', '|', '`', '\t']) {
        return None;
    }
    let slashes = before[..at].bytes().rev().take_while(|b| *b == b'\\').count();
    let ticks = before[..at].bytes().filter(|b| *b == b'`').count();
    (slashes % 2 == 0 && ticks % 2 == 0).then_some(query)
}

/// Whether the caret's line is inside a fenced code block.
fn in_code_block(text: &str, caret: usize) -> bool {
    let c = commands::byte_at(text, caret);
    let line_start = text[..c].rfind('\n').map_or(0, |i| i + 1);
    let line = text[line_start..].split('\n').next().unwrap_or("");
    markdown::inside_code(&text[..line_start], line)
}

/// Write the destination `dest` for the `[[` whose target starts at char
/// `start`, the caret being at char `caret`: the target typed so far (and
/// any rest of it after the caret) is replaced; an existing `|label` and
/// `]]` are kept, and `]]` is added when missing. Returns the caret after
/// the link.
pub(super) fn insert_link(text: &mut String, start: usize, caret: usize, dest: &str) -> usize {
    let s = commands::byte_at(text, start);
    let c = commands::byte_at(text, caret).max(s);
    let line_end = text[c..].find('\n').map_or(text.len(), |i| c + i);
    let rest = &text[c..line_end];
    // What follows belongs to this link only up to the next one.
    let rest = &rest[..rest.find("[[").unwrap_or(rest.len())];
    let pipe = rest.find('|');
    let close = rest.find("]]");
    let target_end = c + match (pipe, close) {
        (Some(p), Some(cl)) => p.min(cl),
        (Some(p), None) => p,
        (None, Some(cl)) => cl,
        (None, None) => 0,
    };
    // A label already there stays instead of the one that comes with it.
    let dest = if pipe.is_some_and(|p| close.is_none_or(|cl| p < cl)) { dest.split('|').next().unwrap_or(dest).trim_end_matches('\\') } else { dest };
    let mut insert = dest.to_owned();
    if pipe.is_none() && close.is_none() {
        insert.push_str("]]");
    }
    text.replace_range(s..target_end, &insert);
    let after = s + insert.len();
    let caret_byte = if close.is_some() {
        let line_end = text[after..].find('\n').map_or(text.len(), |i| after + i);
        text[after..line_end].find("]]").map_or(after, |i| after + i + 2)
    } else {
        after
    };
    start + text[s..caret_byte].chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_end(text: &str) -> Option<&str> {
        typing_link(text, text.chars().count())
    }

    #[test]
    fn typing_after_brackets_is_a_link_query() {
        assert_eq!(at_end("See [["), Some(""));
        assert_eq!(at_end("See [[Calc"), Some("Calc"));
        assert_eq!(at_end("é [[Ünïcode#Lim"), Some("Ünïcode#Lim"));
        assert_eq!(at_end("[[A]] and [[B"), Some("B"));
        // Finished, labelled, escaped, in code, or on an earlier line.
        assert_eq!(at_end("[[A]]"), None);
        assert_eq!(at_end("[[A|lab"), None);
        assert_eq!(at_end("\\[[A"), None);
        assert_eq!(at_end("`[[A"), None);
        assert_eq!(at_end("``[[A"), Some("A"));
        assert_eq!(at_end("[[A\nB"), None);
        // In the middle of a link, before its `]]`.
        assert_eq!(typing_link("[[Calculus]]", 5), Some("Cal"));
        assert!(in_code_block("```\n[[A", 7));
        assert!(!in_code_block("```\nx\n```\n[[A", 13));
    }

    #[test]
    fn inserting_keeps_labels_and_closes_links() {
        let mut t = String::from("See [[cal");
        let caret = insert_link(&mut t, 6, 9, "Calculus");
        assert_eq!(t, "See [[Calculus]]");
        assert_eq!(caret, t.chars().count());

        // Replaces the rest of the target, keeps the label.
        let mut t = String::from("[[Calx|my label]] after");
        let caret = insert_link(&mut t, 2, 5, "Math/Calculus");
        assert_eq!(t, "[[Math/Calculus|my label]] after");
        assert_eq!(caret, "[[Math/Calculus|my label]]".chars().count());

        // A later link on the line is left alone.
        let mut t = String::from("[[é [[B]]");
        let caret = insert_link(&mut t, 2, 3, "Élan");
        assert_eq!(t, "[[Élan]] [[B]]");
        assert_eq!(caret, 8);

        // An unfinished label keeps its text.
        let mut t = String::from("[[ca|x");
        insert_link(&mut t, 2, 4, "Calc");
        assert_eq!(t, "[[Calc|x");
    }
}

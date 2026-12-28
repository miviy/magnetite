//! The equation in the form: drawn, and typed into where it is drawn. What a
//! key does to its LaTeX is up to [`math::edit`].
use eframe::egui::{
    self, output::IMEOutput, pos2, text::CCursor, text::CCursorRange, text_selection::visuals::paint_text_cursor, vec2, Align2, CornerRadius,
    Event, EventFilter, Id, Key, Modifiers, PointerButton, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, WidgetInfo,
};

use super::{look, picture, Form};
use crate::notes::math::{
    self,
    edit::{Change, Go, Stop},
};

/// The size of its letters.
const SIZE: f32 = 19.0;

/// A drawn equation on the screen.
struct Placed {
    origin: Pos2,
    size: f32,
    stops: Vec<Stop>,
}

impl Placed {
    /// From `x` and `y` of a place, right and up in its letters' sizes.
    fn at(&self, s: &Stop, right: f32, up: f32) -> Pos2 {
        self.origin + vec2(s.x + right, -(s.y + up)) * self.size
    }

    fn stop(&self, at: usize) -> Option<&Stop> {
        self.stops.iter().find(|s| s.at == at)
    }

    fn caret(&self, s: &Stop) -> Rect {
        let right = if s.empty { 0.12 * s.em } else { 0.0 };
        Rect::from_min_max(self.at(s, right, 0.8 * s.em), self.at(s, right, -0.22 * s.em))
    }

    fn empty(&self, s: &Stop) -> Rect {
        Rect::from_min_max(self.at(s, 0.04 * s.em, s.h), self.at(s, (Stop::BOX - 0.04) * s.em, -s.d))
    }

    /// The place closest to a point.
    fn nearest(&self, p: Pos2) -> Option<usize> {
        let far = |s: &&Stop| if s.empty { self.empty(s) } else { self.caret(s) }.distance_sq_to_pos(p);
        self.stops.iter().min_by(|a, b| far(a).total_cmp(&far(b))).map(|s| s.at)
    }

    /// From one place of a row to another.
    fn between(&self, from: usize, to: usize) -> Option<Rect> {
        let (a, b) = (self.stop(from)?, self.stop(to)?);
        let width = if b.empty { Stop::BOX * b.em } else { 0.0 };
        let up = |s: &Stop| s.h.max(0.75 * s.em);
        let down = |s: &Stop| s.d.max(0.2 * s.em);
        Some(Rect::from_two_pos(self.at(a, 0.0, up(a)), self.at(b, width, -down(b))))
    }
}

impl Form {
    /// The caret is in the drawn equation, and shows.
    pub(super) fn touch(&mut self, ui: &egui::Ui, id: Id) {
        self.moved = ui.input(|i| i.time);
        self.in_source = false;
        ui.memory_mut(|m| m.request_focus(id));
        ui.ctx().request_repaint();
    }

    /// The equation, with its caret. Returns whether Enter was pressed.
    pub(super) fn drawn(&mut self, ui: &mut egui::Ui, id: Id, field: Id, ime: bool) -> bool {
        let mut done = false;
        let mut follow = false;
        if ui.memory(|m| m.has_focus(id)) {
            let filter = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
            ui.memory_mut(|m| m.set_focus_lock_filter(id, filter));
            self.in_source = false;
            if self.caret.follow(&mut self.tex) {
                let was = (self.caret.at(), self.tex.len());
                done = self.keys(ui, field, ime);
                follow = was != (self.caret.at(), self.tex.len());
            }
        }
        let under = ui.painter().add(egui::Shape::Noop);
        let shown = egui::Frame::new().inner_margin(8.0).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("equation_drawn").max_height(180.0).show(ui, |ui| self.draw(ui, id, field, follow));
        });
        let focused = ui.memory(|m| m.has_focus(id));
        let hovered = shown.response.contains_pointer();
        ui.painter().set(under, crate::textbox::shape(ui, shown.response.rect, focused, hovered, crate::theme::radius()));
        done
    }

    fn draw(&mut self, ui: &mut egui::Ui, id: Id, field: Id, follow: bool) {
        let room = ui.available_width();
        let ink = ui.visuals().text_color();
        let edited = |ui: &egui::Ui, form: &Form| {
            let look = look(ui, SIZE, ink);
            ui.fonts_mut(|fonts| math::edited(fonts, &form.tex, form.own_line, look, room - 4.0))
        };
        let Some(mut eq) = edited(ui, self) else {
            // It shows as it is written, and is mended there.
            let galley = picture(ui, &self.tex, self.own_line, SIZE, room, ink);
            let (rect, response) = ui.allocate_exact_size(vec2(room, galley.size().y.max(44.0)), Sense::click());
            ui.painter().galley(rect.center() - galley.size() / 2.0, galley, ink);
            if response.clicked() || ui.memory(|m| m.has_focus(id)) {
                self.in_source = true;
                ui.memory_mut(|m| m.request_focus(field));
            }
            return;
        };
        let (rect, _) = ui.allocate_exact_size(vec2(room, eq.galley.size().y.max(44.0)), Sense::hover());
        let response = ui.interact(rect, id, Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Text);
        response.widget_info(|| WidgetInfo::text_edit(true, &self.tex, &self.tex, "Equation"));
        let place = |form: &Form, eq: &math::Edited| {
            let size = eq.galley.size();
            let mut corner = rect.center() - size / 2.0;
            if size.x > room {
                // As much of a wide one as shows the caret.
                let x = eq.stops.iter().find(|s| s.at == form.caret.at()).map_or(0.0, |s| eq.origin.x + s.x * eq.size);
                corner.x = rect.left() - (x - room / 2.0).clamp(0.0, size.x - room);
            }
            (corner, Placed { origin: corner + eq.origin.to_vec2(), size: eq.size, stops: eq.stops.clone() })
        };
        let (mut corner, mut placed) = place(self, &eq);
        let pressed = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.button_pressed(PointerButton::Primary));
        let point = response.interact_pointer_pos();
        if pressed || (response.dragged_by(PointerButton::Primary) && response.drag_delta() != Vec2::ZERO) || response.double_clicked() {
            if pressed && self.in_source {
                // Its places are those of the source with all its braces.
                self.caret.follow(&mut self.tex);
                if let Some(now) = edited(ui, self) {
                    eq = now;
                    (corner, placed) = place(self, &eq);
                }
            }
            if self.caret.follow(&mut self.tex) {
                if response.double_clicked() {
                    self.caret.select_row();
                } else if let Some(at) = point.and_then(|p| placed.nearest(p)) {
                    let select = !pressed || ui.input(|i| i.modifiers.shift);
                    self.caret.put(at, select);
                }
                self.touch(ui, id);
            }
        }
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect.expand(8.0)));
        let v = ui.visuals();
        let focused = ui.memory(|m| m.has_focus(id));
        let empty = self.tex.trim().is_empty();
        if focused {
            if let Some(s) = self.caret.selected() {
                if let Some(rect) = placed.between(s.start, s.end) {
                    painter.rect_filled(rect, CornerRadius::same(2), v.selection.bg_fill);
                }
            } else if let Some(rect) = self.caret.part_around().and_then(|p| placed.between(p.start, p.end)) {
                // Which part is typed in: a caret after x² may be in the power
                // or behind it.
                painter.rect_filled(rect.expand2(vec2(2.0, 1.0)), CornerRadius::same(2), v.selection.bg_fill.gamma_multiply(0.35));
            }
        }
        if empty {
            let hint = "Type an equation here, such as 1/2 or x^2";
            let font = egui::TextStyle::Body.resolve(ui.style());
            let text = painter.text(rect.center(), Align2::CENTER_CENTER, hint, font, v.weak_text_color());
            if focused {
                let caret = Rect::from_min_max(pos2(text.left() - 3.0, text.top()), pos2(text.left() - 3.0, text.bottom()));
                self.show_caret(ui, &painter, caret, rect);
            }
            return;
        }
        for s in placed.stops.iter().filter(|s| s.empty) {
            let here = focused && s.at == self.caret.at();
            let line = if here { v.selection.stroke.color } else { v.weak_text_color() };
            painter.rect_stroke(placed.empty(s), CornerRadius::same(2), Stroke::new(1.0, line), StrokeKind::Inside);
        }
        painter.galley(corner, eq.galley, ink);
        if let Some(stop) = placed.stop(self.caret.at()).filter(|_| focused) {
            let caret = placed.caret(stop);
            self.show_caret(ui, &painter, caret, rect);
            if follow {
                ui.scroll_to_rect(caret.expand(6.0), None);
            }
        }
    }

    fn show_caret(&self, ui: &egui::Ui, painter: &egui::Painter, caret: Rect, area: Rect) {
        paint_text_cursor(ui, painter, caret, ui.input(|i| i.time) - self.moved);
        let to_global = ui.ctx().layer_transform_to_global(ui.layer_id()).unwrap_or_default();
        let ime = IMEOutput { rect: to_global * area, cursor_rect: to_global * caret, should_interrupt_composition: false };
        ui.output_mut(|o| o.ime = Some(ime));
    }

    /// Below it: what keeps it from being shown, what can be done to a table,
    /// or a hint. The room is always there, so the form doesn't jump.
    pub(super) fn below(&mut self, ui: &mut egui::Ui, id: Id) {
        let problem = if self.tex.trim().is_empty() { None } else { math::problem(&self.tex) };
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_height(24.0);
            if let Some(problem) = problem {
                ui.label(RichText::new(problem.message).small().color(ui.visuals().warn_fg_color));
                return;
            }
            if self.in_source {
                return;
            }
            if let Some(columns) = self.caret.table() {
                let changes = [
                    (Change::AddRow, "+ Row", "Add a row (Shift+Enter)", true),
                    (Change::RemoveRow, "\u{2212} Row", "Remove this row", true),
                    (Change::AddColumn, "+ Column", "Add a column", columns),
                    (Change::RemoveColumn, "\u{2212} Column", "Remove this column", columns),
                ];
                for (change, label, tip, _) in changes.into_iter().filter(|c| c.3) {
                    if ui.small_button(label).on_hover_text(tip).clicked() && self.caret.follow(&mut self.tex) {
                        self.caret.change(&mut self.tex, change);
                        self.touch(ui, id);
                    }
                }
                return;
            }
            let hint = if self.caret.in_script() {
                "Space or \u{2192} goes back to the line"
            } else if self.caret.part_around().is_some() {
                "Tab goes to the next part, \u{2192} moves out"
            } else {
                "Type / for a fraction, ^ for a power, _ for an index"
            };
            ui.label(RichText::new(hint).small().weak());
        });
    }

    /// This frame's keys. Returns whether Enter was one.
    fn keys(&mut self, ui: &egui::Ui, field: Id, ime: bool) -> bool {
        let mut done = false;
        let mut events = Vec::new();
        ui.input_mut(|i| {
            i.events.retain(|e| {
                let ours = match e {
                    Event::Text(_) | Event::Copy | Event::Cut | Event::Paste(_) | Event::Ime(egui::ImeEvent::Commit(_)) => true,
                    Event::Key { key, pressed: true, modifiers, .. } if !ime => is_ours(*key, *modifiers),
                    _ => false,
                };
                if ours {
                    events.push(e.clone());
                }
                !ours
            });
        });
        if events.is_empty() {
            return false;
        }
        self.moved = ui.input(|i| i.time);
        ui.ctx().request_repaint();
        let mut events = events.into_iter();
        while let Some(event) = events.next() {
            let (caret, tex) = (&mut self.caret, &mut self.tex);
            match event {
                Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) => {
                    let Some(rest) = caret.text(tex, &text) else { continue };
                    // The rest is LaTeX, typed where that is.
                    let over = caret.source_range();
                    let end = over.start + rest.len();
                    tex.replace_range(over, rest);
                    let end = tex[..end].chars().count();
                    self.later = events.collect();
                    self.in_source = true;
                    super::super::put_cursors(ui.ctx(), field, CCursorRange::one(CCursor::new(end)));
                    ui.memory_mut(|m| m.request_focus(field));
                    return false;
                }
                Event::Copy => {
                    if let Some(copied) = caret.copied() {
                        ui.ctx().copy_text(copied.to_owned());
                    }
                }
                Event::Cut => {
                    if let Some(copied) = caret.copied() {
                        ui.ctx().copy_text(copied.to_owned());
                        caret.cut(tex);
                    }
                }
                Event::Paste(text) => caret.paste(tex, &text),
                Event::Key { key, modifiers, .. } => {
                    let shift = modifiers.shift;
                    let far = modifiers.command || modifiers.alt;
                    match key {
                        Key::Enter if shift => caret.new_line(tex),
                        Key::Enter => {
                            done = true;
                            self.later = events.collect();
                            break;
                        }
                        Key::Tab => caret.tab(shift),
                        Key::Backspace => caret.backspace(tex),
                        Key::Delete => caret.delete(tex),
                        Key::ArrowLeft => caret.go(if far { Go::Start } else { Go::Left }, shift),
                        Key::ArrowRight => caret.go(if far { Go::End } else { Go::Right }, shift),
                        Key::ArrowUp => caret.go(Go::Up, shift),
                        Key::ArrowDown => caret.go(Go::Down, shift),
                        Key::Home => caret.go(Go::Start, shift),
                        Key::End => caret.go(Go::End, shift),
                        Key::A => caret.select_all(),
                        Key::Z if !shift => caret.undo(tex),
                        Key::Z | Key::Y => caret.redo(tex),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        done
    }
}

/// Whether a key does something in the drawn equation.
fn is_ours(key: Key, m: Modifiers) -> bool {
    match key {
        Key::Enter | Key::Tab => !m.command && !m.alt,
        Key::Backspace | Key::Delete | Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown | Key::Home | Key::End => true,
        Key::A | Key::Z | Key::Y => m.command && !m.alt,
        _ => false,
    }
}

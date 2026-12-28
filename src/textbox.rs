//! The box around every field you type in.
//!
//! A soft fill, room around the text and one ring while the cursor is in it,
//! so any field looks like a place to type before it is clicked. Add a field
//! as `ui.add(TextBox::new(edit))` (or `.show(ui)` for its galley), never as
//! a bare `TextEdit`. Two exceptions carry less of a box:
//! * [`TextBox::title`]: a heading that can be edited in place;
//! * [`TextBox::in_card`]: a line in a [`card`] of fields that belong together.

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, Rect, Response, Shape, Stroke, StrokeKind, TextEdit, Ui};

use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Soft,
    Title,
    Bare,
}

pub struct TextBox<'t> {
    edit: TextEdit<'t>,
    look: Look,
    margin: Option<Margin>,
}

impl<'t> TextBox<'t> {
    pub fn new(edit: TextEdit<'t>) -> Self {
        Self { edit, look: Look::Soft, margin: None }
    }

    /// The name of what is shown: a heading until it is pointed at.
    pub fn title(edit: TextEdit<'t>) -> Self {
        Self { edit, look: Look::Title, margin: Some(TITLE_MARGIN) }
    }

    /// A line in a [`card`], which draws the box.
    pub fn in_card(edit: TextEdit<'t>) -> Self {
        Self { edit, look: Look::Bare, margin: None }
    }

    /// Room around the text, where the usual doesn't fit. The field's own
    /// `TextEdit::margin` is not used.
    pub fn margin(mut self, margin: Margin) -> Self {
        self.margin = Some(margin);
        self
    }

    pub fn show(self, ui: &mut Ui) -> egui::text_edit::TextEditOutput {
        let margin = self.margin.unwrap_or_else(|| margin(ui));
        // Under the text, but drawn by what the field turns out to be: its
        // first frame has the right look too.
        let under = ui.painter().add(Shape::Noop);
        let out = self.edit.frame(Frame::new().inner_margin(margin)).show(ui);
        let r = &out.response.response;
        let shown = match self.look {
            Look::Soft => true,
            Look::Title => r.has_focus() || r.hovered(),
            Look::Bare => false,
        };
        if shown && ui.is_rect_visible(r.rect) {
            ui.painter().set(under, shape(ui, r.rect, r.has_focus(), r.hovered(), theme::radius()));
        }
        out
    }
}

impl egui::Widget for TextBox<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        self.show(ui).response.response
    }
}

const TITLE_MARGIN: Margin = Margin::symmetric(4, 2);

/// Room around the text of a field: a little more than in a button, so the
/// two are about as tall. Follows the density.
pub fn margin(ui: &Ui) -> Margin {
    Margin::symmetric(10, ui.spacing().button_padding.y as i8 + 1)
}

/// The fill of a field nobody is typing in. Mixed from the theme's field
/// colour, so changing that one still changes every field.
pub fn fill(ui: &Ui, hovered: bool) -> Color32 {
    let c = theme::current(ui);
    // Dark themes need more of it to stand out from cards and dialogs too. A
    // field darker than the page already does, and some would vanish in it.
    let brightness = |c: Color32| u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b());
    let tint = if brightness(c.field) < brightness(c.base) {
        0.0
    } else if ui.visuals().dark_mode {
        0.06
    } else {
        0.035
    };
    theme::mix(c.field, c.text, if hovered { tint + 0.03 } else { tint })
}

/// The box itself, for `rect`. Also for what looks like a field and isn't a
/// `TextEdit`.
pub fn shape(ui: &Ui, rect: Rect, focused: bool, hovered: bool, radius: f32) -> Shape {
    let c = theme::current(ui);
    let corners = CornerRadius::same(radius.round() as u8);
    if focused {
        let line = egui::epaint::RectShape::new(rect, corners, c.field, Stroke::new(1.0, c.accent), StrokeKind::Inside);
        Shape::Vec(vec![ring(ui, rect, radius), line.into()])
    } else {
        egui::epaint::RectShape::new(rect, corners, fill(ui, hovered), theme::divider(c.border), StrokeKind::Inside).into()
    }
}

/// The soft line around the field in use. Outside of it, so nothing moves.
fn ring(ui: &Ui, rect: Rect, radius: f32) -> Shape {
    let corners = CornerRadius::same(radius.round() as u8);
    let line = Stroke::new(2.0, theme::current(ui).accent.gamma_multiply(0.28));
    egui::epaint::RectShape::stroke(rect, corners, line, StrokeKind::Outside).into()
}

/// A number that can be dragged or typed: while it is typed it has the same
/// ring as other fields.
pub struct Number<'a>(pub egui::DragValue<'a>);

impl egui::Widget for Number<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let r = ui.add(self.0);
        if r.has_focus() && ui.is_rect_visible(r.rect) {
            ui.painter().add(ring(ui, r.rect, theme::radius()));
            let line = Stroke::new(1.0, theme::current(ui).accent);
            ui.painter().rect_stroke(r.rect, theme::radius(), line, StrokeKind::Inside);
        }
        r
    }
}

/// Room between the edge of a [`card`] and its lines.
const CARD_PAD: i8 = 10;

/// Fields that belong together, on one surface. `focused`: one of them has
/// the cursor.
pub fn card<R>(ui: &mut Ui, focused: bool, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    let under = ui.painter().add(Shape::Noop);
    let out = Frame::new().inner_margin(Margin::symmetric(CARD_PAD, 4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    });
    ui.painter().set(under, shape(ui, out.response.rect, focused, false, theme::card_radius()));
    out
}

/// The line between two lines of a [`card`], from `inset` to its edge.
pub fn card_line(ui: &mut Ui, inset: f32) {
    let r = ui.max_rect();
    let line = theme::divider(theme::current(ui).border);
    ui.painter().hline(r.left() + inset..=r.right() + f32::from(CARD_PAD), ui.cursor().top(), line);
    ui.add_space(1.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &egui::Context, add: impl FnMut(&mut Ui)) {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))), ..Default::default() };
        let _ = ctx.run_ui(input, add);
    }

    #[test]
    fn typing_in_a_field_moves_nothing() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("field");
        let mut rects = Vec::new();
        for focused in [false, true, true] {
            if focused {
                ctx.memory_mut(|m| m.request_focus(id));
            }
            frame(&ctx, |ui| {
                let mut text = "Room 310".to_owned();
                let r = ui.add(TextBox::new(TextEdit::singleline(&mut text).id(id)));
                rects.push((r.rect, ui.label("below").rect));
            });
        }
        assert!(ctx.memory(|m| m.has_focus(id)));
        assert!(rects.windows(2).all(|w| w[0] == w[1]), "{rects:?}");
    }

    #[test]
    fn a_field_is_as_tall_as_a_button_or_a_little_taller() {
        let ctx = egui::Context::default();
        frame(&ctx, |ui| {
            let mut text = String::new();
            let field = ui.add(TextBox::new(TextEdit::singleline(&mut text))).rect.height();
            let button = ui.button("Add").rect.height();
            assert!((0.0..=8.0).contains(&(field - button)), "{field} beside {button}");
        });
    }
}

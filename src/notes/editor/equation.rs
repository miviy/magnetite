//! The form that writes an equation: the drawn equation, which is typed into
//! like text ([`drawn`]), buttons for the parts people use most, and its LaTeX.
mod drawn;

use std::ops::Range;

use eframe::egui::{
    self,
    text::{CCursor, CCursorRange},
    vec2, Color32, Id, Key, KeyboardShortcut, Modifiers, Sense, TextEdit,
};

use crate::notes::math::{self, edit};
use crate::textbox::TextBox;
use crate::theme;

/// The buttons' pages. Each part is what it writes: a selection goes in its
/// first empty braces, and typing goes on in the next ones.
const PARTS: [(&str, &[Part]); 4] = [
    (
        "Structures",
        &[
            Part("Fraction", r"\frac{}{}", r"\frac{a}{b}"),
            Part("Power", "^{}", "x^n"),
            Part("Index", "_{}", "x_n"),
            Part("Square root", r"\sqrt{}", r"\sqrt{x}"),
            Part("Root", r"\sqrt[]{}", r"\sqrt[n]{x}"),
            Part("Parentheses that grow", r"\left({}\right)", r"\left(\tfrac{a}{b}\right)"),
            Part("Absolute value", r"\left|{}\right|", r"|x|"),
            Part("Text", r"\text{}", r"\text{abc}"),
            Part("Sum", r"\sum_{}^{}", r"\sum_i^n"),
            Part("Product", r"\prod_{}^{}", r"\prod_i^n"),
            Part("Integral", r"\int_{}^{}", r"\int_a^b"),
            Part("Limit", r"\lim_{}", r"\lim_{x\to 0}"),
            Part("Matrix", r"\begin{pmatrix} {} & {} \\ {} & {} \end{pmatrix}", r"\left(\begin{smallmatrix} a & b \\ c & d \end{smallmatrix}\right)"),
            Part("Cases", r"\begin{cases} {} & \text{if } \\ {} & \text{otherwise} \end{cases}", r"\left\{\begin{smallmatrix} a \\ b \end{smallmatrix}\right."),
            Part("Lines lined up at =", r"\begin{aligned} {} &= {} \\ {} &= {} \end{aligned}", r"\begin{smallmatrix} a &= b \\ &= c \end{smallmatrix}"),
            Part("Binomial", r"\binom{}{}", r"\tbinom{n}{k}"),
            Part("Vector", r"\vec{}", r"\vec{v}"),
            Part("Hat", r"\hat{}", r"\hat{x}"),
            Part("Line above", r"\overline{}", r"\overline{x}"),
            Part("Brace below", r"\underbrace{}_{}", r"\underbrace{x}_n"),
        ],
    ),
    (
        "Greek",
        &[
            Part("alpha", r"\alpha", ""), Part("beta", r"\beta", ""), Part("gamma", r"\gamma", ""), Part("delta", r"\delta", ""),
            Part("epsilon", r"\varepsilon", ""), Part("zeta", r"\zeta", ""), Part("eta", r"\eta", ""), Part("theta", r"\theta", ""),
            Part("kappa", r"\kappa", ""), Part("lambda", r"\lambda", ""), Part("mu", r"\mu", ""), Part("nu", r"\nu", ""),
            Part("xi", r"\xi", ""), Part("pi", r"\pi", ""), Part("rho", r"\rho", ""), Part("sigma", r"\sigma", ""),
            Part("tau", r"\tau", ""), Part("phi", r"\varphi", ""), Part("chi", r"\chi", ""), Part("psi", r"\psi", ""),
            Part("omega", r"\omega", ""), Part("Gamma", r"\Gamma", ""), Part("Delta", r"\Delta", ""), Part("Theta", r"\Theta", ""),
            Part("Lambda", r"\Lambda", ""), Part("Pi", r"\Pi", ""), Part("Sigma", r"\Sigma", ""), Part("Phi", r"\Phi", ""),
            Part("Psi", r"\Psi", ""), Part("Omega", r"\Omega", ""),
        ],
    ),
    (
        "Symbols",
        &[
            Part("Times", r"\times", ""), Part("Dot", r"\cdot", ""), Part("Divided by", r"\div", ""), Part("Plus or minus", r"\pm", ""),
            Part("Not equal", r"\ne", ""), Part("About equal", r"\approx", ""), Part("Identical", r"\equiv", ""), Part("Proportional", r"\propto", ""),
            Part("At most", r"\le", ""), Part("At least", r"\ge", ""), Part("Much less", r"\ll", ""), Part("Much greater", r"\gg", ""),
            Part("Infinity", r"\infty", ""), Part("Partial", r"\partial", ""), Part("Nabla", r"\nabla", ""), Part("Degrees", r"^\circ", r"x^\circ"),
            Part("In", r"\in", ""), Part("Not in", r"\notin", ""), Part("Subset", r"\subseteq", ""), Part("Empty set", r"\emptyset", ""),
            Part("Union", r"\cup", ""), Part("Intersection", r"\cap", ""), Part("For all", r"\forall", ""), Part("There is", r"\exists", ""),
            Part("And", r"\land", ""), Part("Or", r"\lor", ""), Part("Not", r"\neg", ""), Part("Real numbers", r"\mathbb{R}", ""),
            Part("Integers", r"\mathbb{Z}", ""), Part("Dots", r"\cdots", ""),
        ],
    ),
    (
        "Arrows",
        &[
            Part("To", r"\to", ""), Part("From", r"\gets", ""), Part("Both ways", r"\leftrightarrow", ""), Part("Implies", r"\implies", ""),
            Part("If and only if", r"\iff", ""), Part("Maps to", r"\mapsto", ""), Part("Up", r"\uparrow", ""), Part("Down", r"\downarrow", ""),
            Part("Equilibrium", r"\rightleftharpoons", ""), Part("Arrow with text", r"\xrightarrow{}", r"\xrightarrow{abc}"),
        ],
    ),
];

/// A button: its name, what it writes, and what it shows if that is something
/// else.
struct Part(&'static str, &'static str, &'static str);

/// An equation being written.
#[derive(Default)]
pub(super) struct Form {
    pub tex: String,
    /// On a line of its own rather than in a line of text.
    pub own_line: bool,
    /// Whether it can be: a table's cell has one line.
    pub can_own_line: bool,
    /// It is in the note already.
    pub existing: bool,
    pub focus: bool,
    pub page: usize,
    /// An input method's text isn't final yet.
    pub composing: bool,
    /// The caret in the drawn equation.
    pub caret: edit::Caret,
    /// The LaTeX was typed in last, not the drawn equation: the buttons write
    /// there.
    pub in_source: bool,
    /// When the caret last moved, for its blinking.
    pub moved: f64,
    /// Keys pressed in one frame with one that moved the focus on: they go
    /// where that went, in the next.
    pub later: Vec<egui::Event>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reply {
    Nothing,
    Done,
    Remove,
    Cancel,
}

impl Form {
    pub(super) fn show(&mut self, ui: &mut egui::Ui, id: Id) -> Reply {
        let mut reply = Reply::Nothing;
        ui.set_width(400.0);
        let later = std::mem::take(&mut self.later);
        ui.input_mut(|i| i.events.splice(0..0, later).for_each(drop));
        let field = id.with("tex");
        let drawn = id.with("drawn");
        let focus = std::mem::take(&mut self.focus);
        if focus {
            // One that can't be read is mended in its LaTeX.
            self.in_source = !self.caret.follow(&mut self.tex);
            self.caret.put(self.tex.len(), false);
            let end = CCursor::new(self.tex.chars().count());
            super::put_cursors(ui.ctx(), field, CCursorRange::one(end));
        }
        // Enter, Tab and Escape may be meant for an input method.
        let mut ime = self.composing;
        ui.input(|i| {
            for event in &i.events {
                if let egui::Event::Ime(event) = event {
                    ime = true;
                    self.composing = matches!(event, egui::ImeEvent::Preedit { text, .. } if !text.is_empty());
                }
            }
        });
        if ui.memory(|m| m.has_focus(field)) {
            self.in_source = true;
            if !ime {
                if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                    reply = Reply::Done;
                }
                if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
                    self.next_place(ui.ctx(), field);
                }
            }
        }
        if self.drawn(ui, drawn, field, ime) {
            reply = Reply::Done;
        }
        self.below(ui, drawn);
        ui.horizontal(|ui| {
            for (i, (name, _)) in PARTS.iter().enumerate() {
                ui.selectable_value(&mut self.page, i, *name);
            }
        });
        self.buttons(ui, field, drawn);
        ui.add_space(4.0);
        let edit = TextBox::new(TextEdit::multiline(&mut self.tex)
            .id(field)
            .font(egui::TextStyle::Monospace)
            .hint_text(r"Or write LaTeX, such as \frac{a}{b}")
            .desired_width(f32::INFINITY)
            .desired_rows(1)
            .lock_focus(true)
            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)));
        egui::ScrollArea::vertical().id_salt(id.with("scroll")).max_height(110.0).show(ui, |ui| ui.add(edit));
        if focus {
            // A field not shown yet can't keep it.
            ui.memory_mut(|m| m.request_focus(if self.in_source { field } else { drawn }));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let own = ui.add_enabled(self.can_own_line, egui::Checkbox::new(&mut self.own_line, "On its own line"));
            own.on_disabled_hover_text("A table's cell has only one line");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Done").on_hover_text("Enter. Shift+Enter starts a line below.").clicked() {
                    reply = Reply::Done;
                }
                if ui.button("Cancel").clicked() {
                    reply = Reply::Cancel;
                }
                if self.existing && ui.button("Remove").clicked() {
                    reply = Reply::Remove;
                }
            });
        });
        if !ime && ui.input(|i| i.key_pressed(Key::Escape)) {
            reply = Reply::Cancel;
        }
        reply
    }

    fn buttons(&mut self, ui: &mut egui::Ui, field: Id, drawn: Id) {
        const COLUMNS: usize = 10;
        let parts = PARTS[self.page.min(PARTS.len() - 1)].1;
        let gap = 4.0;
        let width = (ui.available_width() - gap * (COLUMNS - 1) as f32) / COLUMNS as f32;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(gap, gap);
            for row in parts.chunks(COLUMNS) {
                ui.horizontal(|ui| {
                    for Part(name, tex, shown) in row {
                        let (rect, r) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
                        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, *name));
                        let look = ui.style().interact(&r);
                        ui.painter().rect_filled(rect, look.corner_radius, look.weak_bg_fill);
                        let shown = if shown.is_empty() { tex } else { shown };
                        let g = picture(ui, shown, false, 12.0, width - 4.0, look.text_color());
                        ui.painter().with_clip_rect(rect.intersect(ui.clip_rect())).galley(rect.center() - g.size() / 2.0, g, look.text_color());
                        if r.on_hover_text(*name).clicked() {
                            if self.in_source {
                                self.insert(ui.ctx(), field, tex);
                            } else {
                                self.caret.follow(&mut self.tex);
                                self.caret.part(&mut self.tex, tex);
                                self.touch(ui, drawn);
                            }
                        }
                    }
                });
            }
        });
    }

    /// Whether the equation is another one than `was`, which the form opened
    /// with. Braces added to type in it don't make it one.
    pub(super) fn changed(&self, was: &str) -> bool {
        self.tex != was && self.tex != edit::braced(was)
    }

    fn insert(&mut self, ctx: &egui::Context, field: Id, part: &str) {
        let n = self.tex.chars().count();
        let selected = TextEdit::load_state(ctx, field).and_then(|s| s.cursor.char_range()).map_or(n..n, |c| super::char_range(&c));
        let caret = put(&mut self.tex, selected.start.min(n)..selected.end.min(n), part);
        super::put_cursors(ctx, field, CCursorRange::one(CCursor::new(caret)));
        ctx.memory_mut(|m| m.request_focus(field));
    }

    /// The caret goes to the next empty braces, or else out of those it is in.
    fn next_place(&self, ctx: &egui::Context, field: Id) {
        let n = self.tex.chars().count();
        let at = TextEdit::load_state(ctx, field).and_then(|s| s.cursor.char_range()).map_or(n, |c| super::char_range(&c).end);
        super::put_cursors(ctx, field, CCursorRange::one(CCursor::new(next_place(&self.tex, at))));
    }
}

/// `tex` laid out in the interface.
pub(super) fn picture(ui: &egui::Ui, tex: &str, display: bool, size: f32, room: f32, color: Color32) -> std::sync::Arc<egui::Galley> {
    let look = look(ui, size, color);
    ui.fonts_mut(|fonts| math::line(fonts, tex, display, look, room, math::PLACE))
}

fn look(ui: &egui::Ui, size: f32, color: Color32) -> math::Look {
    let v = ui.visuals();
    math::Look { font: theme::note(size), color, broken: v.error_fg_color, on: v.panel_fill }
}

/// Write `part` over characters `selected`. Returns where the caret goes.
fn put(tex: &mut String, selected: Range<usize>, part: &str) -> usize {
    let byte = |s: &str, i: usize| s.char_indices().nth(i).map_or(s.len(), |(b, _)| b);
    let at = byte(tex, selected.start)..byte(tex, selected.end);
    let inner = tex[at.clone()].to_owned();
    let mut part = part.to_owned();
    if let Some(i) = part.find("{}").filter(|_| !inner.is_empty()) {
        part.insert_str(i + 1, &inner);
    } else if !inner.is_empty() {
        part = format!("{inner}{part}");
    }
    // A command's name ends where something else begins.
    let after = tex[at.end..].chars().next();
    let name = part.rsplit('\\').next().is_some_and(|n| part.contains('\\') && !n.is_empty() && n.chars().all(|c| c.is_ascii_alphabetic()));
    if name && after.is_none_or(|c| c.is_ascii_alphabetic()) {
        part.push(' ');
    }
    let empty = part.find("[]").or_else(|| part.find("{}")).map(|i| i + 1);
    let caret = selected.start + part[..empty.unwrap_or(part.len())].chars().count();
    tex.replace_range(at, &part);
    caret
}

fn next_place(tex: &str, at: usize) -> usize {
    let chars: Vec<char> = tex.chars().collect();
    let pair = |i: usize| matches!((chars.get(i), chars.get(i + 1)), (Some('{'), Some('}')) | (Some('['), Some(']')));
    (at..chars.len()).find(|&i| pair(i)).or_else(|| (at..chars.len()).find(|&i| matches!(chars[i], '}' | ']'))).map_or(chars.len(), |i| i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_button_writes_an_equation() {
        for Part(name, tex, shown) in PARTS.iter().flat_map(|(_, parts)| *parts) {
            assert_eq!(math::problem(tex), None, "{name}");
            assert_eq!(math::problem(shown), None, "{name}");
        }
    }

    #[test]
    fn parts_go_around_a_selection_and_typing_goes_on_inside() {
        let with = |tex: &str, selected: Range<usize>, part: &str| {
            let mut tex = tex.to_owned();
            let caret = put(&mut tex, selected, part);
            tex.insert(tex.char_indices().nth(caret).map_or(tex.len(), |(b, _)| b), '|');
            tex
        };
        assert_eq!(with("", 0..0, r"\frac{}{}"), r"\frac{|}{}");
        assert_eq!(with("a+b", 0..3, r"\frac{}{}"), r"\frac{a+b}{|}");
        assert_eq!(with("x", 1..1, "^{}"), "x^{|}");
        assert_eq!(with("xy", 1..1, r"\pi"), r"x\pi |y");
        assert_eq!(with("x", 0..1, r"\sqrt{}"), r"\sqrt{x}|");
        assert_eq!(with("", 0..0, r"\sqrt[]{}"), r"\sqrt[|]{}");
        assert_eq!(next_place(r"\frac{a}{}", 7), 9);
        assert_eq!(next_place(r"\frac{a}{b}", 7), 8);
        assert_eq!(next_place("ab", 1), 2);
    }
}

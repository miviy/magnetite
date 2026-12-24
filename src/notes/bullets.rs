//! The marks bulleted lists show at each level. They are only how a note is
//! drawn and printed: the file keeps plain Markdown bullets, so other apps
//! read it as before. The app has a style, and a note can have its own.

use eframe::egui::{self, pos2, vec2, Color32, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui};
use serde::{Deserialize, Serialize};

use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bullet {
    Disc,
    Circle,
    Square,
    Box,
    Diamond,
    Diamonds,
    Arrow,
    Arrowhead,
    Star,
    Dash,
}

impl Bullet {
    pub const ALL: [Bullet; 10] = [
        Bullet::Disc,
        Bullet::Circle,
        Bullet::Square,
        Bullet::Box,
        Bullet::Diamond,
        Bullet::Diamonds,
        Bullet::Arrow,
        Bullet::Arrowhead,
        Bullet::Star,
        Bullet::Dash,
    ];

    /// Saved in `settings.json` and `note-marks.json`. Never change one.
    fn id(self) -> &'static str {
        match self {
            Bullet::Disc => "disc",
            Bullet::Circle => "circle",
            Bullet::Square => "square",
            Bullet::Box => "box",
            Bullet::Diamond => "diamond",
            Bullet::Diamonds => "diamonds",
            Bullet::Arrow => "arrow",
            Bullet::Arrowhead => "arrowhead",
            Bullet::Star => "star",
            Bullet::Dash => "dash",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Bullet::Disc => "Disc",
            Bullet::Circle => "Circle",
            Bullet::Square => "Square",
            Bullet::Box => "Box",
            Bullet::Diamond => "Diamond",
            Bullet::Diamonds => "Four diamonds",
            Bullet::Arrow => "Arrow",
            Bullet::Arrowhead => "Arrowhead",
            Bullet::Star => "Star",
            Bullet::Dash => "Dash",
        }
    }

    /// The character printed for it.
    pub fn glyph(self) -> &'static str {
        match self {
            Bullet::Disc => "\u{2022}",
            Bullet::Circle => "\u{25e6}",
            Bullet::Square => "\u{25aa}",
            Bullet::Box => "\u{2751}",
            Bullet::Diamond => "\u{25c6}",
            Bullet::Diamonds => "\u{2756}",
            Bullet::Arrow => "\u{2192}",
            Bullet::Arrowhead => "\u{27a2}",
            Bullet::Star => "\u{2605}",
            Bullet::Dash => "\u{2013}",
        }
    }

    /// Draw it at `center` beside text of `size`. Drawn rather than written:
    /// not every font has these characters.
    pub fn paint(self, painter: &Painter, center: Pos2, size: f32, color: Color32) {
        let at = |x: f32, y: f32| center + vec2(x, y) * size;
        let line = Stroke::new((size * 0.075).max(1.0), color);
        let fill = |points: Vec<Pos2>| {
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        };
        match self {
            Bullet::Disc => {
                painter.circle_filled(center, size * 0.15, color);
            }
            Bullet::Circle => {
                painter.circle_stroke(center, size * 0.15, line);
            }
            Bullet::Square => {
                painter.rect_filled(Rect::from_center_size(center, vec2(size, size) * 0.28), 0.0, color);
            }
            Bullet::Box => {
                let square = Rect::from_min_max(at(-0.2, -0.2), at(0.13, 0.13));
                painter.rect_stroke(square, 0.0, line, StrokeKind::Inside);
                // Its shadow, below and to the right.
                painter.rect_filled(Rect::from_min_max(at(0.13, -0.12), at(0.21, 0.21)), 0.0, color);
                painter.rect_filled(Rect::from_min_max(at(-0.12, 0.13), at(0.13, 0.21)), 0.0, color);
            }
            Bullet::Diamond => fill(vec![at(0.0, -0.21), at(0.21, 0.0), at(0.0, 0.21), at(-0.21, 0.0)]),
            Bullet::Diamonds => {
                for (x, y) in [(0.0, -0.16), (0.16, 0.0), (0.0, 0.16), (-0.16, 0.0)] {
                    fill(vec![at(x, y - 0.115), at(x + 0.115, y), at(x, y + 0.115), at(x - 0.115, y)]);
                }
            }
            Bullet::Arrow => {
                painter.line_segment([at(-0.28, 0.0), at(0.22, 0.0)], line);
                fill(vec![at(0.06, -0.16), at(0.3, 0.0), at(0.06, 0.16)]);
            }
            Bullet::Arrowhead => {
                let (tip, notch) = (at(0.3, 0.0), at(-0.12, 0.0));
                painter.add(Shape::closed_line(vec![at(-0.24, -0.19), tip, at(-0.24, 0.19), notch], Stroke::new((size * 0.055).max(0.8), color)));
                fill(vec![notch, tip, at(-0.24, 0.19)]);
            }
            Bullet::Star => {
                // Its five points, and the inner corner between the two legs.
                let point = |i: f32| {
                    let (sin, cos) = (i * std::f32::consts::TAU / 5.0).sin_cos();
                    at(sin * 0.27, -cos * 0.27)
                };
                let p = [0.0, 1.0, 2.0, 3.0, 4.0].map(point);
                let below = at(0.0, 0.27 * 0.382);
                fill(vec![p[4], p[1], below]);
                fill(vec![p[0], p[2], below]);
                fill(vec![p[0], below, p[3]]);
            }
            Bullet::Dash => {
                painter.line_segment([at(-0.2, 0.0), at(0.2, 0.0)], line);
            }
        }
    }
}

/// The bullets of the three outermost levels; deeper ones start over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<String>", into = "Vec<String>")]
pub struct Bullets(pub [Bullet; 3]);

impl Default for Bullets {
    fn default() -> Self {
        Self::PRESETS[0]
    }
}

impl From<Vec<String>> for Bullets {
    /// A level whose bullet this version doesn't know has its default.
    fn from(ids: Vec<String>) -> Self {
        let mut out = Self::default();
        for (bullet, id) in out.0.iter_mut().zip(&ids) {
            if let Some(known) = Bullet::ALL.into_iter().find(|b| b.id() == id) {
                *bullet = known;
            }
        }
        out
    }
}

impl From<Bullets> for Vec<String> {
    fn from(bullets: Bullets) -> Self {
        bullets.0.iter().map(|b| b.id().to_owned()).collect()
    }
}

impl Bullets {
    pub const PRESETS: [Bullets; 6] = {
        use Bullet::*;
        [
            Bullets([Disc, Circle, Square]),
            Bullets([Diamonds, Arrowhead, Square]),
            Bullets([Box, Box, Box]),
            Bullets([Arrow, Diamond, Disc]),
            Bullets([Star, Circle, Square]),
            Bullets([Arrowhead, Circle, Square]),
        ]
    };

    pub fn at(self, level: usize) -> Bullet {
        self.0[level % self.0.len()]
    }

    /// What they are, for a screen reader and hover text.
    pub fn label(self) -> String {
        self.0.map(|b| b.label().to_lowercase()).join(", ")
    }
}

/// How lists are drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListLook {
    pub bullets: Bullets,
    /// How much further in each level is, in ems.
    pub step: f32,
    /// Finished checklist items are crossed out.
    pub cross_out: bool,
}

impl ListLook {
    /// The step of a list indent of 100%: a nested item's marker is right
    /// under the text of the one it is in.
    pub const STEP: f32 = 1.4;
}

impl Default for ListLook {
    fn default() -> Self {
        Self { bullets: Bullets::default(), step: Self::STEP, cross_out: true }
    }
}

/// The list look of the open document, as the toolbar's list menus change it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListChoices {
    pub bullets: Bullets,
    pub cross_out: bool,
    /// Which of them the note has of its own; `None` for a document that
    /// can't (one opened from another folder).
    pub own: Option<OwnLists>,
    /// The document shows its Markdown, where bullets look as written.
    pub source: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OwnLists {
    pub bullets: bool,
    pub cross_out: bool,
}

/// The menu beside the toolbar's bullet button. True when a preset was
/// clicked, which also makes the lines at the caret bullets.
pub fn bullets_menu(ui: &mut Ui, lists: &mut ListChoices) -> bool {
    let picked = picker(ui, &mut lists.bullets);
    footer(ui, lists.own.as_mut().map(|own| &mut own.bullets), lists.source);
    picked
}

/// The menu beside the toolbar's checklist button. True when a choice was
/// clicked, which also makes the lines at the caret checklist items.
pub fn checklist_menu(ui: &mut Ui, lists: &mut ListChoices) -> bool {
    ui.set_min_width(220.0);
    let mut picked = false;
    for (cross_out, text) in [(true, "Cross out finished items"), (false, "Keep finished items as they are")] {
        let mut label = egui::RichText::new(text);
        if cross_out {
            label = label.strikethrough();
        }
        if ui.add(egui::Button::selectable(lists.cross_out == cross_out, label)).clicked() {
            lists.cross_out = cross_out;
            picked = true;
        }
    }
    footer(ui, lists.own.as_mut().map(|own| &mut own.cross_out), lists.source);
    picked
}

/// Whether the choice is this note's `own`, and where it shows.
fn footer(ui: &mut Ui, own: Option<&mut bool>, source: bool) {
    if own.is_none() && !source {
        return;
    }
    ui.separator();
    ui.reset_style(); // a menu's leaves a checkbox without its box
    if let Some(own) = own {
        ui.checkbox(own, "Only in this note").on_hover_text("Off: the look of every note without its own");
    }
    if source {
        ui.label(egui::RichText::new("Shows in formatted editing, reading view and print.").small().weak());
    }
}

const CARD: egui::Vec2 = vec2(100.0, 64.0);
const CHOICE_W: f32 = 26.0;
/// Room for "Level 1" before its choices.
const LEVEL_W: f32 = 58.0;

/// Choose a preset, or the bullet of each level. True when a preset was
/// clicked, even the one already in use.
pub fn picker(ui: &mut Ui, bullets: &mut Bullets) -> bool {
    let mut picked = false;
    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
    for row in Bullets::PRESETS.chunks(3) {
        ui.horizontal(|ui| {
            for &preset in row {
                if card(ui, preset, preset == *bullets).clicked() {
                    *bullets = preset;
                    picked = true;
                }
            }
        });
    }
    ui.separator();
    ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
    for (level, bullet) in bullets.0.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(LEVEL_W, CHOICE_W), Sense::hover());
            let font = egui::TextStyle::Body.resolve(ui.style());
            ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, format!("Level {}", level + 1), font, ui.visuals().text_color());
            for option in Bullet::ALL {
                let name = format!("Level {}: {}", level + 1, option.label().to_lowercase());
                if choice(ui, option, *bullet == option, &name).clicked() {
                    *bullet = option;
                }
            }
        });
    }
    picked
}

/// The bullets of the three levels side by side from `left`, for a control
/// that opens the [`picker`].
pub fn paint_row(painter: &Painter, left: Pos2, bullets: Bullets, color: Color32) {
    for (i, bullet) in bullets.0.into_iter().enumerate() {
        bullet.paint(painter, left + vec2(8.0 + 22.0 * i as f32, 0.0), 16.0, color);
    }
}

/// A frame around something to choose, by its state.
fn frame(ui: &Ui, rect: Rect, response: &egui::Response, selected: bool) {
    let v = ui.visuals();
    if selected {
        ui.painter().rect_filled(rect, theme::radius(), theme::selected_fill(v));
    } else if response.hovered() {
        ui.painter().rect_filled(rect, theme::radius(), v.widgets.hovered.weak_bg_fill);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(rect, theme::radius(), Stroke::new(1.5, v.hyperlink_color), StrokeKind::Inside);
    }
}

fn choice(ui: &mut Ui, bullet: Bullet, selected: bool, name: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(CHOICE_W, CHOICE_W), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, ui.is_enabled(), selected, name));
    if ui.is_rect_visible(rect) {
        frame(ui, rect, &response, selected);
        let color = if selected { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
        bullet.paint(ui.painter(), rect.center(), 18.0, color);
    }
    response.on_hover_text(bullet.label())
}

/// A preset as a small page with an item of each level.
fn card(ui: &mut Ui, preset: Bullets, selected: bool) -> egui::Response {
    let name = preset.label();
    let (rect, response) = ui.allocate_exact_size(CARD, Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, ui.is_enabled(), selected, &name));
    if ui.is_rect_visible(rect) {
        frame(ui, rect, &response, selected);
        let v = ui.visuals();
        let (border, color) = if selected { (v.hyperlink_color, v.strong_text_color()) } else { (v.widgets.noninteractive.bg_stroke.color, v.text_color()) };
        ui.painter().rect_stroke(rect, theme::radius(), Stroke::new(1.0, border), StrokeKind::Inside);
        for (level, bullet) in preset.0.into_iter().enumerate() {
            let y = rect.top() + 16.0 + 16.0 * level as f32;
            let x = rect.left() + 14.0 + 14.0 * level as f32;
            bullet.paint(ui.painter(), pos2(x, y), 16.0, color);
            let text = Rect::from_min_max(pos2(x + 12.0, y - 1.5), pos2(rect.right() - 10.0, y + 1.5));
            ui.painter().rect_filled(text, 1.5, v.weak_text_color().gamma_multiply(0.45));
        }
    }
    response.on_hover_text(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_are_saved_by_name_and_read_leniently() {
        for style in Bullets::PRESETS {
            let json = serde_json::to_string(&style).unwrap();
            assert_eq!(serde_json::from_str::<Bullets>(&json).unwrap(), style, "{json}");
        }
        assert_eq!(serde_json::to_string(&Bullets::default()).unwrap(), r#"["disc","circle","square"]"#);
        let read = |json: &str| serde_json::from_str::<Bullets>(json).unwrap().0;
        assert_eq!(read(r#"["star","hologram"]"#), [Bullet::Star, Bullet::Circle, Bullet::Square]);
        assert_eq!(read(r#"["dash","dash","dash","dash"]"#), [Bullet::Dash; 3]);
        assert!(Bullet::ALL.iter().enumerate().all(|(i, a)| Bullet::ALL[..i].iter().all(|b| b.id() != a.id() && b.glyph() != a.glyph())));
    }

    #[test]
    fn deeper_levels_start_over() {
        let shown: Vec<Bullet> = (0..5).map(|level| Bullets::default().at(level)).collect();
        assert_eq!(shown, [Bullet::Disc, Bullet::Circle, Bullet::Square, Bullet::Disc, Bullet::Circle]);
    }
}

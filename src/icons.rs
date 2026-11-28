//! Small vector icons and the compact toolbar button style that shows them.
//!
//! Icons are painted rather than drawn from a font, so they stay crisp at any
//! zoom and never fall back to a missing-glyph box.

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontId, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui,
};

/// Height of toolbar buttons; icon buttons are square-ish at this height.
pub const BUTTON_H: f32 = 26.0;
const ICON_W: f32 = 28.0;
/// Side of the square every icon is drawn in.
const BOX: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Bullets,
    Numbers,
    Checklist,
    Quote,
    Link,
    Find,
    Reading,
    Outline,
    Home,
    More,
    Plus,
    Chevron,
    Indent,
    Outdent,
}

/// Paint `icon` centred on `center`.
pub fn paint(painter: &Painter, center: Pos2, icon: Icon, color: Color32) {
    let r = Rect::from_center_size(center, vec2(BOX, BOX));
    let stroke = Stroke::new(1.4, color);
    let fine = Stroke::new(1.1, color);
    let rows = [r.top() + 2.5, r.center().y, r.bottom() - 2.5];
    let rule = |y: f32, from: f32, to: f32| {
        painter.line_segment([pos2(from, y), pos2(to, y)], stroke);
    };
    match icon {
        Icon::Bullets => {
            for y in rows {
                painter.circle_filled(pos2(r.left() + 1.6, y), 1.5, color);
                rule(y, r.left() + 5.0, r.right());
            }
        }
        Icon::Numbers => {
            for (digit, y) in ["1", "2", "3"].into_iter().zip(rows) {
                painter.text(
                    pos2(r.left() + 1.8, y),
                    Align2::CENTER_CENTER,
                    digit,
                    FontId::proportional(6.5),
                    color,
                );
                rule(y, r.left() + 5.0, r.right());
            }
        }
        Icon::Checklist => {
            for (checked, y) in [(true, r.top() + 3.5), (false, r.bottom() - 3.5)] {
                let b = Rect::from_center_size(pos2(r.left() + 2.6, y), vec2(5.2, 5.2));
                painter.rect_stroke(b, 1.0, fine, StrokeKind::Inside);
                if checked {
                    let tick = vec![
                        pos2(b.left() + 1.2, y),
                        pos2(b.center().x - 0.2, b.bottom() - 1.3),
                        pos2(b.right() - 1.0, b.top() + 1.1),
                    ];
                    painter.add(Shape::line(tick, fine));
                }
                rule(y, r.left() + 7.5, r.right());
            }
        }
        Icon::Quote => {
            painter.line_segment(
                [
                    pos2(r.left() + 1.0, r.top() + 1.0),
                    pos2(r.left() + 1.0, r.bottom() - 1.0),
                ],
                Stroke::new(2.2, color),
            );
            for (i, y) in rows.into_iter().enumerate() {
                rule(y, r.left() + 5.0, if i == 2 { r.right() - 4.0 } else { r.right() });
            }
        }
        Icon::Link => {
            // Two overlapping links of a chain along the rising diagonal.
            let dir = vec2((-FRAC_PI_4).cos(), (-FRAC_PI_4).sin());
            for side in [-1.0, 1.0] {
                let c = r.center() + dir * (3.0 * side);
                painter.add(Shape::closed_line(stadium(c, dir, 2.1, 2.4), stroke));
            }
        }
        Icon::Find => {
            let lens = r.center() - vec2(1.8, 1.8);
            painter.circle_stroke(lens, 4.3, stroke);
            painter.line_segment([lens + vec2(3.0, 3.0), r.right_bottom()], stroke);
        }
        Icon::Reading => {
            let left = r.left() + 0.5;
            let right = r.right() - 0.5;
            let mid = r.center().x;
            for edge in [left, right] {
                let shoulder = (edge + mid) * 0.5;
                painter.add(Shape::closed_line(
                    vec![
                        pos2(mid, r.top() + 3.5),
                        pos2(shoulder, r.top() + 1.5),
                        pos2(edge, r.top() + 1.5),
                        pos2(edge, r.bottom() - 2.5),
                        pos2(shoulder, r.bottom() - 2.5),
                        pos2(mid, r.bottom() - 0.5),
                    ],
                    fine,
                ));
            }
        }
        Icon::Outline => {
            painter.rect_stroke(r.shrink2(vec2(0.0, 1.0)), 1.5, stroke, StrokeKind::Inside);
            let x = r.right() - 4.5;
            painter.line_segment([pos2(x, r.top() + 1.0), pos2(x, r.bottom() - 1.0)], fine);
        }
        Icon::Home => {
            painter.add(Shape::line(
                vec![r.left_center(), pos2(r.center().x, r.top() + 1.0), r.right_center()],
                stroke,
            ));
            painter.add(Shape::line(
                vec![
                    pos2(r.left() + 2.0, r.center().y),
                    pos2(r.left() + 2.0, r.bottom() - 1.0),
                    pos2(r.right() - 2.0, r.bottom() - 1.0),
                    pos2(r.right() - 2.0, r.center().y),
                ],
                stroke,
            ));
        }
        Icon::More => {
            for x in [-5.0, 0.0, 5.0] {
                painter.circle_filled(r.center() + vec2(x, 0.0), 1.4, color);
            }
        }
        Icon::Plus => {
            rule(r.center().y, r.left() + 2.0, r.right() - 2.0);
            painter.line_segment(
                [pos2(r.center().x, r.top() + 2.0), pos2(r.center().x, r.bottom() - 2.0)],
                stroke,
            );
        }
        Icon::Indent | Icon::Outdent => {
            rule(rows[0], r.left(), r.right());
            rule(rows[1], r.left() + 6.0, r.right());
            rule(rows[2], r.left(), r.right());
            let (y, near, far) = (rows[1], r.left() + 0.5, r.left() + 4.0);
            let (base, tip) = if icon == Icon::Indent { (near, far) } else { (far, near) };
            painter.add(Shape::convex_polygon(
                vec![pos2(base, y - 2.5), pos2(tip, y), pos2(base, y + 2.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Chevron => {
            let c = r.center();
            painter.add(Shape::line(
                vec![
                    pos2(c.x - 3.0, c.y - 1.5),
                    pos2(c.x, c.y + 1.5),
                    pos2(c.x + 3.0, c.y - 1.5),
                ],
                fine,
            ));
        }
    }
}

/// Outline of a pill shape centred on `c`, `half_len` along `dir`.
fn stadium(c: Pos2, dir: egui::Vec2, half_len: f32, radius: f32) -> Vec<Pos2> {
    const STEPS: usize = 10;
    let normal = vec2(-dir.y, dir.x);
    let mut points = Vec::with_capacity(2 * (STEPS + 1));
    for (end, start_angle) in [(c + dir * half_len, -FRAC_PI_2), (c - dir * half_len, FRAC_PI_2)] {
        for i in 0..=STEPS {
            let t = start_angle + PI * i as f32 / STEPS as f32;
            points.push(end + (dir * t.cos() + normal * t.sin()) * radius);
        }
    }
    points
}

/// Background and text colour for a flat toolbar button in its current state.
fn colors(ui: &Ui, response: &Response, selected: bool) -> (Option<Color32>, Color32) {
    let v = ui.visuals();
    if !ui.is_enabled() {
        return (None, v.weak_text_color());
    }
    let fill = if selected {
        Some(v.selection.bg_fill)
    } else if response.hovered() || response.has_focus() {
        Some(v.widgets.hovered.weak_bg_fill)
    } else {
        None
    };
    let fg = if selected || response.hovered() {
        v.strong_text_color()
    } else {
        v.text_color()
    };
    (fill, fg)
}

fn flat_button(ui: &mut Ui, size: egui::Vec2, selected: bool, label: &str) -> (Response, Color32) {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label));
    let (fill, fg) = colors(ui, &response, selected);
    if let Some(fill) = fill.filter(|_| ui.is_rect_visible(rect)) {
        ui.painter().rect_filled(rect, 5.0, fill);
    }
    (response, fg)
}

/// A flat square button showing a painted icon. `tip` names the action.
pub fn button(ui: &mut Ui, icon: Icon, selected: bool, tip: &str) -> Response {
    let (response, fg) = flat_button(ui, vec2(ICON_W, BUTTON_H), selected, tip);
    paint(ui.painter(), response.rect.center(), icon, fg);
    response.on_hover_text(tip)
}

/// A flat button showing a short label or symbol in the same style as [`button`].
pub fn text_button(ui: &mut Ui, text: impl Into<RichText>, selected: bool, tip: &str) -> Response {
    let text: RichText = text.into();
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let width = (galley.size().x + 12.0).max(ICON_W);
    let (response, fg) = flat_button(ui, vec2(width, BUTTON_H), selected, tip);
    let pos = response.rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, fg);
    response.on_hover_text(tip)
}

/// A flat button with a label and a small chevron, for opening a menu.
pub fn menu_button(ui: &mut Ui, text: impl Into<RichText>, tip: &str) -> Response {
    let text: RichText = text.into();
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let width = galley.size().x + 26.0;
    let (response, fg) = flat_button(ui, vec2(width, BUTTON_H), false, tip);
    let rect = response.rect;
    let pos = pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, fg);
    paint(
        ui.painter(),
        pos2(rect.right() - 10.0, rect.center().y),
        Icon::Chevron,
        fg,
    );
    response.on_hover_text(tip)
}

/// A thin vertical rule between toolbar groups.
pub fn separator(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, BUTTON_H), Sense::hover());
    let x = rect.center().x;
    let color = ui.visuals().widgets.noninteractive.bg_stroke.color;
    ui.painter().line_segment(
        [pos2(x, rect.top() + 6.0), pos2(x, rect.bottom() - 6.0)],
        Stroke::new(1.0, color),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stadium_is_closed_and_symmetric() {
        let dir = vec2(1.0, 0.0);
        let points = stadium(Pos2::ZERO, dir, 2.0, 1.0);
        assert_eq!(points.len(), 22);
        let max_x = points.iter().map(|p| p.x).fold(f32::MIN, f32::max);
        let min_x = points.iter().map(|p| p.x).fold(f32::MAX, f32::min);
        assert!((max_x - 3.0).abs() < 1e-4 && (min_x + 3.0).abs() < 1e-4);
    }

    #[test]
    fn clicks_activate_icon_buttons() {
        let ctx = egui::Context::default();
        let mut center = Pos2::ZERO;
        let mut clicked = false;
        for pressed in [None, Some(true), Some(false)] {
            let mut events = vec![egui::Event::PointerMoved(center)];
            if let Some(pressed) = pressed {
                events.push(egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                });
            }
            let _ = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let response = button(ui, Icon::Bullets, true, "Bulleted list");
                    center = response.rect.center();
                    clicked |= response.clicked();
                },
            );
        }
        assert!(clicked);
    }
}

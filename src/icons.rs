//! Small vector icons and the compact toolbar button style that shows them.
//!
//! Icons are painted rather than drawn from a font, so they stay crisp at any
//! zoom and never fall back to a missing-glyph box.

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

use eframe::egui::{
    self, emath::TSTransform, pos2, vec2, Align2, Color32, FontId, Painter, Pos2, Rect, Response, RichText, Sense,
    Shape, Stroke, StrokeKind, Ui,
};

/// Height of toolbar buttons; icon buttons are square-ish at this height.
pub const BUTTON_H: f32 = 26.0;
/// Width of an icon button.
pub const ICON_W: f32 = 28.0;
/// Side of the square every icon is drawn in.
const BOX: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Board,
    Grid,
    Bullets,
    Numbers,
    Checklist,
    Quote,
    Link,
    Find,
    Reading,
    Outline,
    /// A window divided in two.
    Split,
    Home,
    More,
    Plus,
    Chevron,
    /// Previous / next (chevrons pointing left and right).
    Back,
    Forward,
    Undo,
    Redo,
    Indent,
    Outdent,
    ClearFormatting,
    Painter,
    // Navigation and app chrome.
    Sun,
    Calendar,
    Stack,
    Star,
    StarFilled,
    Archive,
    Check,
    Hash,
    Folder,
    /// A folder with a plus.
    NewFolder,
    Notebook,
    Page,
    Trash,
    Gear,
    Keyboard,
    Close,
    // Task details.
    Repeat,
    Bell,
    Text,
    /// Fonts: a capital A.
    Font,
    Clock,
    Timer,
    Play,
    Pause,
    Skip,
    Stop,
    /// A place (event location).
    Pin,
    /// A note kept at the top of its folder: a drawing pin.
    Pushpin,
    /// Version history: a clock face turning back.
    History,
    // Notes toolbar inserts and reordering.
    Table,
    CodeBlock,
    Divider,
    ArrowUp,
    ArrowDown,
    /// A picture in a note.
    Image,
    /// Copy to the clipboard: one sheet over another.
    Copy,
    /// Sort lines: rules getting shorter beside a downward arrow.
    Sort,
    Filter,
    /// A code or data file in the notes tree.
    CodeFile,
    /// Printing: a printer with a sheet coming out.
    Print,
    /// The note graph: a few dots joined by lines.
    Graph,
    /// Zoom out, and its pair [`Icon::Plus`].
    Minus,
    /// Fit everything in view: four corners.
    Fit,
    /// AI assistants (MCP): a plug with its cord.
    Plug,
    /// More about something: an "i" in a circle.
    Info,
    /// Something to know before going on: "!" in a triangle.
    Warning,
    /// The window's layout: a frame with a sidebar and a top bar.
    Layout,
    /// Appearance: a circle half filled (light and dark).
    Contrast,
    // The drawing canvas.
    /// A pencil: a drawing, and the pen.
    Drawing,
    /// The arrow of a mouse.
    Pointer,
    Highlighter,
    Eraser,
    Line,
    Arrow,
    Square,
    RoundSquare,
    Circle,
    Triangle,
    Diamond,
}

/// Paint `icon` centred on `center` at the standard 14-point size.
pub fn paint(painter: &Painter, center: Pos2, icon: Icon, color: Color32) {
    paint_sized(painter, center, icon, color, BOX);
}

/// Paint `icon` centred on `center`, scaled to fit a `size`-point square.
pub fn paint_sized(painter: &Painter, center: Pos2, icon: Icon, color: Color32, size: f32) {
    let mut shapes = shapes(painter, center, icon, color);
    let scale = size / BOX;
    if (scale - 1.0).abs() > f32::EPSILON {
        // Scale about the centre so the icon stays where it was asked to be.
        let t = TSTransform::new(center.to_vec2() * (1.0 - scale), scale);
        for shape in &mut shapes {
            shape.transform(t);
        }
    }
    painter.extend(shapes);
}

/// Points along a circular arc from angle `a0` to `a1` (radians, clockwise on screen).
fn arc(c: Pos2, radius: f32, a0: f32, a1: f32) -> Vec<Pos2> {
    let steps = ((a1 - a0).abs() / TAU * 28.0).ceil().max(2.0) as usize;
    (0..=steps).map(|i| {
        let a = a0 + (a1 - a0) * i as f32 / steps as f32;
        c + radius * vec2(a.cos(), a.sin())
    }).collect()
}

/// The ten corners of a five-pointed star.
fn star_points(c: Pos2, outer: f32) -> [Pos2; 10] {
    let inner = outer * 0.45;
    std::array::from_fn(|i| {
        let a = -FRAC_PI_2 + i as f32 * PI / 5.0;
        let rad = if i % 2 == 0 { outer } else { inner };
        c + rad * vec2(a.cos(), a.sin())
    })
}

#[allow(clippy::too_many_lines)]
fn shapes(painter: &Painter, center: Pos2, icon: Icon, color: Color32) -> Vec<Shape> {
    let r = Rect::from_center_size(center, vec2(BOX, BOX));
    let stroke = Stroke::new(1.4, color);
    let fine = Stroke::new(1.1, color);
    let rows = [r.top() + 2.5, r.center().y, r.bottom() - 2.5];
    let mut out: Vec<Shape> = Vec::with_capacity(8);
    let rule = |out: &mut Vec<Shape>, y: f32, from: f32, to: f32| {
        out.push(Shape::line_segment([pos2(from, y), pos2(to, y)], stroke));
    };
    let c = r.center();
    match icon {
        Icon::Board => {
            for (x, height) in [(0.5, 12.0), (5.5, 8.0), (10.5, 10.0)] {
                let bar = Rect::from_min_size(r.min + vec2(x, 1.0), vec2(3.0, height));
                out.push(Shape::rect_stroke(bar, 1, fine, StrokeKind::Middle));
            }
        }
        Icon::Grid => {
            for x in [1.0, 8.0] {
                for y in [1.0, 8.0] {
                    let cell = Rect::from_min_size(r.min + vec2(x, y), vec2(5.0, 5.0));
                    out.push(Shape::rect_stroke(cell, 1, stroke, StrokeKind::Middle));
                }
            }
        }
        Icon::Bullets => {
            for y in rows {
                out.push(Shape::circle_filled(pos2(r.left() + 1.6, y), 1.5, color));
                rule(&mut out, y, r.left() + 5.0, r.right());
            }
        }
        Icon::Numbers => {
            for (digit, y) in ["1", "2", "3"].into_iter().zip(rows) {
                let galley = painter.layout_no_wrap(digit.to_owned(), FontId::proportional(6.5), color);
                let pos = Align2::CENTER_CENTER.anchor_size(pos2(r.left() + 1.8, y), galley.size()).min;
                out.push(Shape::galley(pos, galley, color));
                rule(&mut out, y, r.left() + 5.0, r.right());
            }
        }
        Icon::Checklist => {
            // A tick needs the full width of this column to read at 14 pt.
            for y in [c.y - 3.3, c.y + 3.3] {
                let left = pos2(r.left() + 0.6, y);
                out.push(Shape::line(vec![left, left + vec2(1.6, 1.6), left + vec2(4.8, -1.8)], stroke));
                rule(&mut out, y, c.x + 0.6, r.right() - 0.4);
            }
        }
        Icon::Quote => {
            out.push(Shape::line_segment(
                [pos2(r.left() + 1.0, r.top() + 1.0), pos2(r.left() + 1.0, r.bottom() - 1.0)],
                Stroke::new(2.2, color),
            ));
            for (i, y) in rows.into_iter().enumerate() {
                rule(&mut out, y, r.left() + 5.0, if i == 2 { r.right() - 4.0 } else { r.right() });
            }
        }
        Icon::Filter => {
            for (i, width) in [13.0, 9.0, 4.0].into_iter().enumerate() {
                rule(&mut out, rows[i], center.x - width / 2.0, center.x + width / 2.0);
            }
        }
        Icon::Sort => {
            for (i, y) in rows.into_iter().enumerate() {
                rule(&mut out, y, r.left() + 0.5, r.left() + 8.5 - 2.6 * i as f32);
            }
            let x = r.right() - 2.0;
            out.push(Shape::line_segment([pos2(x, r.top() + 1.0), pos2(x, r.bottom() - 1.0)], fine));
            out.push(Shape::line(vec![pos2(x - 2.6, r.bottom() - 3.6), pos2(x, r.bottom() - 1.0), pos2(x + 2.6, r.bottom() - 3.6)], fine));
        }
        Icon::CodeFile => {
            // The page outline with angle brackets in place of its lines.
            let (l, t, rt, b) = (r.left() + 2.0, r.top() + 0.8, r.right() - 2.0, r.bottom() - 0.8);
            let fold = 3.6;
            out.push(Shape::closed_line(
                vec![pos2(l, t), pos2(rt - fold, t), pos2(rt, t + fold), pos2(rt, b), pos2(l, b)],
                fine,
            ));
            out.push(Shape::line(vec![pos2(rt - fold, t), pos2(rt - fold, t + fold), pos2(rt, t + fold)], fine));
            let y = c.y + 1.6;
            out.push(Shape::line(vec![pos2(c.x - 0.6, y - 2.0), pos2(c.x - 2.6, y), pos2(c.x - 0.6, y + 2.0)], fine));
            out.push(Shape::line(vec![pos2(c.x + 0.6, y - 2.0), pos2(c.x + 2.6, y), pos2(c.x + 0.6, y + 2.0)], fine));
        }
        Icon::Text => {
            for (i, y) in rows.into_iter().enumerate() {
                rule(&mut out, y, r.left() + 1.0, if i == 2 { r.right() - 5.0 } else { r.right() - 1.0 });
            }
        }
        Icon::Font => {
            let (l, rt, t, b) = (r.left() + 2.0, r.right() - 2.0, r.top() + 1.0, r.bottom() - 1.0);
            out.push(Shape::line(vec![pos2(l, b), pos2(c.x, t), pos2(rt, b)], stroke));
            // The crossbar, where each leg is 40% of the way up.
            let y = b - (b - t) * 0.4;
            out.push(Shape::line_segment([pos2(l + (c.x - l) * 0.4, y), pos2(rt - (rt - c.x) * 0.4, y)], stroke));
        }
        Icon::Link => {
            // Two overlapping links of a chain along the rising diagonal.
            let dir = vec2((-FRAC_PI_4).cos(), (-FRAC_PI_4).sin());
            for side in [-1.0, 1.0] {
                let lc = c + dir * (3.0 * side);
                out.push(Shape::closed_line(stadium(lc, dir, 2.1, 2.4), stroke));
            }
        }
        Icon::Find => {
            let lens = c - vec2(1.8, 1.8);
            out.push(Shape::circle_stroke(lens, 4.3, stroke));
            out.push(Shape::line_segment([lens + vec2(3.0, 3.0), r.right_bottom()], stroke));
        }
        Icon::Reading => {
            let left = r.left() + 0.5;
            let right = r.right() - 0.5;
            let mid = c.x;
            for edge in [left, right] {
                let shoulder = (edge + mid) * 0.5;
                out.push(Shape::closed_line(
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
        Icon::Split => {
            out.push(Shape::rect_stroke(r.shrink2(vec2(0.0, 1.0)), 1.5, stroke, StrokeKind::Inside));
            out.push(Shape::line_segment([pos2(c.x, r.top() + 1.0), pos2(c.x, r.bottom() - 1.0)], stroke));
        }
        Icon::Outline => {
            out.push(Shape::rect_stroke(r.shrink2(vec2(0.0, 1.0)), 1.5, stroke, StrokeKind::Inside));
            let x = r.right() - 4.5;
            out.push(Shape::line_segment([pos2(x, r.top() + 1.0), pos2(x, r.bottom() - 1.0)], fine));
        }
        Icon::Home => {
            out.push(Shape::line(vec![r.left_center(), pos2(c.x, r.top() + 1.0), r.right_center()], stroke));
            out.push(Shape::line(
                vec![
                    pos2(r.left() + 2.0, c.y),
                    pos2(r.left() + 2.0, r.bottom() - 1.0),
                    pos2(r.right() - 2.0, r.bottom() - 1.0),
                    pos2(r.right() - 2.0, c.y),
                ],
                stroke,
            ));
        }
        Icon::More => {
            for x in [-5.0, 0.0, 5.0] {
                out.push(Shape::circle_filled(c + vec2(x, 0.0), 1.4, color));
            }
        }
        Icon::Plus => {
            rule(&mut out, c.y, r.left() + 2.0, r.right() - 2.0);
            out.push(Shape::line_segment([pos2(c.x, r.top() + 2.0), pos2(c.x, r.bottom() - 2.0)], stroke));
        }
        Icon::Minus => rule(&mut out, c.y, r.left() + 2.0, r.right() - 2.0),
        Icon::Graph => {
            let hub = c + vec2(-0.8, 0.6);
            let ends = [c + vec2(-5.0, -4.2), c + vec2(5.0, -3.2), c + vec2(3.4, 5.2)];
            for end in ends {
                out.push(Shape::line_segment([hub, end], fine));
            }
            out.push(Shape::line_segment([ends[1], ends[2]], fine));
            out.push(Shape::circle_filled(hub, 2.2, color));
            for end in ends {
                out.push(Shape::circle_filled(end, 1.6, color));
            }
        }
        Icon::Plug => {
            // Two prongs on a rounded body, the cord leaving below.
            let body = Rect::from_min_max(pos2(c.x - 4.2, c.y - 2.4), pos2(c.x + 4.2, c.y + 2.0));
            out.push(Shape::rect_stroke(body, 2.0, fine, StrokeKind::Inside));
            for x in [c.x - 2.0, c.x + 2.0] {
                out.push(Shape::line_segment([pos2(x, body.top()), pos2(x, r.top() + 0.6)], fine));
            }
            out.push(Shape::line(vec![pos2(c.x, body.bottom()), pos2(c.x, c.y + 4.4), pos2(c.x + 2.4, r.bottom() - 0.4)], fine));
        }
        Icon::Info => {
            out.push(Shape::circle_stroke(c, 6.0, fine));
            out.push(Shape::circle_filled(pos2(c.x, c.y - 2.9), 0.9, color));
            out.push(Shape::line_segment([pos2(c.x, c.y - 0.8), pos2(c.x, c.y + 3.6)], stroke));
        }
        Icon::Warning => {
            let (top, left, right) = (pos2(c.x, r.top() + 0.8), pos2(r.left() + 0.4, r.bottom() - 1.4), pos2(r.right() - 0.4, r.bottom() - 1.4));
            out.push(Shape::closed_line(vec![top, right, left], fine));
            out.push(Shape::line_segment([pos2(c.x, c.y - 2.0), pos2(c.x, c.y + 1.8)], stroke));
            out.push(Shape::circle_filled(pos2(c.x, c.y + 3.7), 0.8, color));
        }
        Icon::Layout => {
            let frame = Rect::from_min_max(pos2(r.left() + 0.5, r.top() + 1.5), pos2(r.right() - 0.5, r.bottom() - 1.5));
            out.push(Shape::rect_stroke(frame, 1.8, fine, StrokeKind::Inside));
            out.push(Shape::line_segment([pos2(frame.left(), frame.top() + 3.2), pos2(frame.right(), frame.top() + 3.2)], fine));
            out.push(Shape::line_segment([pos2(frame.left() + 4.2, frame.top() + 3.2), pos2(frame.left() + 4.2, frame.bottom())], fine));
        }
        Icon::Contrast => {
            out.push(Shape::circle_stroke(c, 6.0, fine));
            let mut half = vec![pos2(c.x, c.y - 6.0)];
            half.extend(arc(c, 6.0, -FRAC_PI_2, FRAC_PI_2));
            out.push(Shape::convex_polygon(half, color, Stroke::NONE));
        }
        Icon::Fit => {
            let (l, t, rt, b) = (r.left() + 1.0, r.top() + 1.0, r.right() - 1.0, r.bottom() - 1.0);
            let k = 3.6;
            for (x, y, dx, dy) in [(l, t, 1.0, 1.0), (rt, t, -1.0, 1.0), (l, b, 1.0, -1.0), (rt, b, -1.0, -1.0)] {
                out.push(Shape::line(vec![pos2(x + k * dx, y), pos2(x, y), pos2(x, y + k * dy)], stroke));
            }
        }
        Icon::Close => {
            let d = 4.0;
            out.push(Shape::line_segment([c + vec2(-d, -d), c + vec2(d, d)], stroke));
            out.push(Shape::line_segment([c + vec2(-d, d), c + vec2(d, -d)], stroke));
        }
        Icon::Indent | Icon::Outdent => {
            rule(&mut out, rows[0], r.left(), r.right());
            rule(&mut out, rows[1], r.left() + 6.0, r.right());
            rule(&mut out, rows[2], r.left(), r.right());
            let (y, near, far) = (rows[1], r.left() + 0.5, r.left() + 4.0);
            let (base, tip) = if icon == Icon::Indent { (near, far) } else { (far, near) };
            out.push(Shape::convex_polygon(
                vec![pos2(base, y - 2.5), pos2(tip, y), pos2(base, y + 2.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::ClearFormatting => {
            // A T with a line through it.
            let top = r.top() + 1.6;
            out.push(Shape::line(vec![pos2(r.left() + 2.6, top + 1.8), pos2(r.left() + 2.6, top), pos2(r.right() - 2.6, top), pos2(r.right() - 2.6, top + 1.8)], stroke));
            out.push(Shape::line_segment([pos2(c.x, top), pos2(c.x, r.bottom() - 1.2)], stroke));
            out.push(Shape::line_segment([r.left_bottom() + vec2(0.4, -2.2), r.right_top() + vec2(-0.4, 5.0)], fine));
        }
        Icon::Painter => {
            // A paint roller: the roll, its arm and the handle.
            let roll = Rect::from_min_max(pos2(r.left() + 0.6, r.top() + 0.8), pos2(r.right() - 3.0, r.top() + 4.8));
            out.push(Shape::rect_stroke(roll, 1.2, stroke, StrokeKind::Inside));
            let (y, x) = (roll.center().y, r.right() - 0.6);
            let mid = c.y + 1.0;
            out.push(Shape::line(vec![pos2(roll.right(), y), pos2(x, y), pos2(x, mid), pos2(c.x - 0.8, mid), pos2(c.x - 0.8, mid + 1.6)], fine));
            let handle = Rect::from_min_max(pos2(c.x - 2.0, mid + 1.6), pos2(c.x + 0.4, r.bottom() - 0.2));
            out.push(Shape::rect_filled(handle, 0.8, color));
        }
        Icon::Chevron => {
            out.push(Shape::line(vec![pos2(c.x - 3.0, c.y - 1.5), pos2(c.x, c.y + 1.5), pos2(c.x + 3.0, c.y - 1.5)], fine));
        }
        Icon::Back | Icon::Forward => {
            let dir = if icon == Icon::Back { -1.0 } else { 1.0 };
            out.push(Shape::line(vec![pos2(c.x - 1.8 * dir, c.y - 4.0), pos2(c.x + 2.2 * dir, c.y), pos2(c.x - 1.8 * dir, c.y + 4.0)], stroke));
        }
        Icon::Undo | Icon::Redo => {
            let dir = if icon == Icon::Undo { -1.0 } else { 1.0 };
            let tip = c + vec2(dir * 6.0, -2.5);
            let mut path = arc(c + vec2(-dir * 1.5, 1.5), 4.0, -FRAC_PI_2, -FRAC_PI_2 - dir * PI);
            path.insert(0, tip);
            path.push(c + vec2(dir * 2.0, 5.5));
            out.push(Shape::line(path, stroke));
            let base = tip - vec2(dir * 3.5, 0.0);
            out.push(Shape::line(vec![base - vec2(0.0, 3.5), tip, base + vec2(0.0, 3.5)], stroke));
        }
        Icon::Pin => {
            let head = pos2(c.x, c.y - 1.8);
            let mut pts = arc(head, 4.2, PI * 0.8, PI * 2.2);
            pts.push(pos2(c.x, r.bottom() - 0.5));
            out.push(Shape::closed_line(pts, fine));
            out.push(Shape::circle_stroke(head, 1.4, fine));
        }
        Icon::Pushpin => {
            let (top, flange) = (r.top() + 1.0, c.y + 1.8);
            out.push(Shape::line_segment([pos2(c.x - 3.2, top), pos2(c.x + 3.2, top)], stroke));
            for side in [-1.0, 1.0] {
                out.push(Shape::line(
                    vec![pos2(c.x + side * 2.0, top), pos2(c.x + side * 2.0, c.y - 1.2), pos2(c.x + side * 4.2, flange)],
                    fine,
                ));
            }
            out.push(Shape::line_segment([pos2(c.x - 4.2, flange), pos2(c.x + 4.2, flange)], stroke));
            out.push(Shape::line_segment([pos2(c.x, flange), pos2(c.x, r.bottom() - 0.3)], fine));
        }
        Icon::Sun => {
            out.push(Shape::circle_stroke(c, 2.9, stroke));
            for i in 0..8 {
                let a = i as f32 * FRAC_PI_4;
                let d = vec2(a.cos(), a.sin());
                out.push(Shape::line_segment([c + d * 4.9, c + d * 6.4], fine));
            }
        }
        Icon::Calendar => {
            let body = Rect::from_min_max(r.min + vec2(1.0, 2.4), r.max - vec2(1.0, 1.0));
            out.push(Shape::rect_stroke(body, 1.8, stroke, StrokeKind::Middle));
            rule(&mut out, c.y - 1.0, body.left(), body.right());
            for x in [c.x - 3.0, c.x + 3.0] {
                out.push(Shape::line_segment([pos2(x, r.top() + 0.4), pos2(x, r.top() + 4.0)], stroke));
            }
            for dx in [-3.0, 0.0, 3.0] {
                out.push(Shape::circle_filled(c + vec2(dx, 2.5), 0.8, color));
            }
        }
        Icon::Stack => {
            let front = Rect::from_min_max(pos2(r.left() + 0.8, r.top() + 4.0), pos2(r.right() - 3.6, r.bottom() - 0.8));
            out.push(Shape::rect_stroke(front, 1.5, stroke, StrokeKind::Inside));
            out.push(Shape::line(
                vec![
                    pos2(front.left() + 3.0, front.top()),
                    pos2(front.left() + 3.0, r.top() + 1.2),
                    pos2(r.right() - 0.8, r.top() + 1.2),
                    pos2(r.right() - 0.8, front.bottom() - 3.0),
                    pos2(front.right(), front.bottom() - 3.0),
                ],
                fine,
            ));
        }
        Icon::Star | Icon::StarFilled => {
            let pts = star_points(c + vec2(0.0, 0.6), 6.6);
            if icon == Icon::StarFilled {
                // A star is concave: fill its pentagon core and five points separately.
                let core: Vec<Pos2> = pts.iter().skip(1).step_by(2).copied().collect();
                out.push(Shape::convex_polygon(core, color, Stroke::NONE));
                for i in (0..10).step_by(2) {
                    let tri = vec![pts[(i + 9) % 10], pts[i], pts[i + 1]];
                    out.push(Shape::convex_polygon(tri, color, Stroke::new(0.6, color)));
                }
            } else {
                out.push(Shape::closed_line(pts.to_vec(), fine));
            }
        }
        Icon::Archive => {
            let lid = Rect::from_min_max(pos2(r.left() + 0.6, r.top() + 1.5), pos2(r.right() - 0.6, r.top() + 5.2));
            out.push(Shape::rect_stroke(lid, 1.0, fine, StrokeKind::Inside));
            out.push(Shape::line(
                vec![
                    pos2(lid.left() + 1.2, lid.bottom()),
                    pos2(lid.left() + 1.2, r.bottom() - 1.0),
                    pos2(lid.right() - 1.2, r.bottom() - 1.0),
                    pos2(lid.right() - 1.2, lid.bottom()),
                ],
                fine,
            ));
            out.push(Shape::line_segment([pos2(c.x - 2.2, lid.bottom() + 2.6), pos2(c.x + 2.2, lid.bottom() + 2.6)], stroke));
        }
        Icon::Check => {
            out.push(Shape::line(vec![pos2(r.left() + 1.5, c.y + 0.3), pos2(c.x - 1.2, r.bottom() - 2.8), pos2(r.right() - 1.0, r.top() + 3.0)], stroke));
        }
        Icon::Copy => {
            let sheet = |min: Pos2| Rect::from_min_size(min, vec2(7.6, 8.8));
            out.push(Shape::rect_stroke(sheet(pos2(r.right() - 9.0, r.bottom() - 9.8)), 1.6, fine, StrokeKind::Middle));
            // The one behind shows only where the front one doesn't cover it.
            let back = sheet(pos2(r.left() + 1.4, r.top() + 1.0));
            out.push(Shape::line(
                vec![
                    pos2(back.left() + 1.8, back.bottom()),
                    pos2(back.left(), back.bottom() - 1.4),
                    pos2(back.left(), back.top() + 1.4),
                    pos2(back.left() + 1.4, back.top()),
                    pos2(back.right() - 1.4, back.top()),
                    pos2(back.right(), back.top() + 1.4),
                ],
                fine,
            ));
        }
        Icon::Hash => {
            for x in [c.x - 1.8, c.x + 2.6] {
                out.push(Shape::line_segment([pos2(x + 0.9, r.top() + 1.5), pos2(x - 0.9, r.bottom() - 1.5)], fine));
            }
            for y in [c.y - 2.3, c.y + 2.3] {
                out.push(Shape::line_segment([pos2(r.left() + 1.5, y), pos2(r.right() - 1.0, y)], fine));
            }
        }
        Icon::Folder => {
            let (l, t, rt, b) = (r.left() + 0.6, r.top() + 2.0, r.right() - 0.6, r.bottom() - 1.5);
            out.push(Shape::closed_line(
                vec![pos2(l, t), pos2(l + 4.6, t), pos2(l + 6.2, t + 1.8), pos2(rt, t + 1.8), pos2(rt, b), pos2(l, b)],
                fine,
            ));
            out.push(Shape::line_segment([pos2(l, t + 3.8), pos2(rt, t + 3.8)], fine));
        }
        Icon::NewFolder => {
            let (l, t, rt, b) = (r.left() + 0.6, r.top() + 1.4, r.right() - 0.6, r.bottom() - 1.4);
            out.push(Shape::closed_line(
                vec![pos2(l, t), pos2(l + 4.6, t), pos2(l + 6.2, t + 1.8), pos2(rt, t + 1.8), pos2(rt, b), pos2(l, b)],
                fine,
            ));
            let p = pos2(c.x, (t + 1.8 + b) / 2.0);
            out.push(Shape::line_segment([p - vec2(2.4, 0.0), p + vec2(2.4, 0.0)], fine));
            out.push(Shape::line_segment([p - vec2(0.0, 2.4), p + vec2(0.0, 2.4)], fine));
        }
        Icon::Notebook => {
            let cover = r.shrink2(vec2(1.5, 1.0));
            out.push(Shape::rect_stroke(cover, 1.8, stroke, StrokeKind::Middle));
            let spine = cover.left() + 3.5;
            out.push(Shape::line_segment([pos2(spine, cover.top() + 0.5), pos2(spine, cover.bottom() - 0.5)], fine));
        }
        Icon::Page => {
            let (l, t, rt, b) = (r.left() + 2.0, r.top() + 0.8, r.right() - 2.0, r.bottom() - 0.8);
            let fold = 3.6;
            out.push(Shape::closed_line(
                vec![pos2(l, t), pos2(rt - fold, t), pos2(rt, t + fold), pos2(rt, b), pos2(l, b)],
                fine,
            ));
            out.push(Shape::line(vec![pos2(rt - fold, t), pos2(rt - fold, t + fold), pos2(rt, t + fold)], fine));
            for y in [c.y + 0.5, c.y + 3.2] {
                out.push(Shape::line_segment([pos2(l + 2.2, y), pos2(rt - 2.2, y)], fine));
            }
        }
        Icon::Print => {
            let (l, rt) = (r.left() + 0.6, r.right() - 0.6);
            let (top, bottom) = (c.y - 2.2, c.y + 2.8);
            let (pl, pr) = (l + 3.0, rt - 3.0);
            // The sheet waiting on top, the printer's body, the printed sheet.
            out.push(Shape::line(vec![pos2(pl, top), pos2(pl, r.top() + 0.8), pos2(pr, r.top() + 0.8), pos2(pr, top)], fine));
            out.push(Shape::line(
                vec![pos2(pl, bottom), pos2(l, bottom), pos2(l, top), pos2(rt, top), pos2(rt, bottom), pos2(pr, bottom)],
                fine,
            ));
            out.push(Shape::closed_line(vec![pos2(pl, c.y + 0.8), pos2(pr, c.y + 0.8), pos2(pr, r.bottom() - 0.6), pos2(pl, r.bottom() - 0.6)], fine));
            out.push(Shape::circle_filled(pos2(rt - 1.9, top + 1.7), 0.8, color));
        }
        Icon::Trash => {
            out.push(Shape::line_segment([pos2(r.left() + 1.0, r.top() + 3.0), pos2(r.right() - 1.0, r.top() + 3.0)], stroke));
            out.push(Shape::line(
                vec![pos2(c.x - 2.2, r.top() + 3.0), pos2(c.x - 2.2, r.top() + 1.0), pos2(c.x + 2.2, r.top() + 1.0), pos2(c.x + 2.2, r.top() + 3.0)],
                fine,
            ));
            out.push(Shape::line(
                vec![pos2(r.left() + 2.6, r.top() + 3.0), pos2(r.left() + 3.4, r.bottom() - 0.8), pos2(r.right() - 3.4, r.bottom() - 0.8), pos2(r.right() - 2.6, r.top() + 3.0)],
                fine,
            ));
            for x in [c.x - 1.4, c.x + 1.4] {
                out.push(Shape::line_segment([pos2(x, r.top() + 5.5), pos2(x, r.bottom() - 3.0)], fine));
            }
        }
        Icon::Gear => {
            out.push(Shape::circle_stroke(c, 4.4, stroke));
            out.push(Shape::circle_stroke(c, 1.7, fine));
            for i in 0..8 {
                let a = i as f32 * FRAC_PI_4 + PI / 8.0;
                let d = vec2(a.cos(), a.sin());
                out.push(Shape::line_segment([c + d * 4.6, c + d * 6.6], Stroke::new(2.0, color)));
            }
        }
        Icon::Keyboard => {
            let body = Rect::from_min_max(pos2(r.left() + 0.3, r.top() + 2.5), pos2(r.right() - 0.3, r.bottom() - 2.5));
            out.push(Shape::rect_stroke(body, 1.8, fine, StrokeKind::Inside));
            for (row, y) in [(0, body.top() + 2.8), (1, body.top() + 5.0)] {
                for k in 0..4 {
                    let x = body.left() + 2.6 + k as f32 * 2.6 + if row == 1 { 1.3 } else { 0.0 };
                    out.push(Shape::circle_filled(pos2(x, y), 0.65, color));
                }
            }
            out.push(Shape::line_segment([pos2(c.x - 2.8, body.bottom() - 2.2), pos2(c.x + 2.8, body.bottom() - 2.2)], fine));
        }
        Icon::Repeat => {
            let pts = arc(c, 4.8, -PI * 0.35, PI * 1.35);
            let end = *pts.last().unwrap_or(&c);
            out.push(Shape::line(pts, stroke));
            // Arrowhead pointing along the arc's direction at its end.
            let a = PI * 1.35;
            let tangent = vec2(-a.sin(), a.cos());
            let normal = vec2(a.cos(), a.sin());
            out.push(Shape::convex_polygon(
                vec![end + tangent * 2.6, end + normal * 2.4 - tangent * 0.6, end - normal * 2.4 - tangent * 0.6],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Bell => {
            let top = r.top() + 1.6;
            let mut pts = vec![pos2(r.left() + 1.5, r.bottom() - 3.0)];
            pts.push(pos2(r.left() + 3.2, r.bottom() - 5.0));
            pts.extend(arc(pos2(c.x, top + 4.0), 3.8, PI, TAU));
            pts.push(pos2(r.right() - 3.2, r.bottom() - 5.0));
            pts.push(pos2(r.right() - 1.5, r.bottom() - 3.0));
            out.push(Shape::closed_line(pts, fine));
            out.push(Shape::line_segment([pos2(c.x - 1.6, r.bottom() - 1.2), pos2(c.x + 1.6, r.bottom() - 1.2)], stroke));
        }
        Icon::Clock => {
            out.push(Shape::circle_stroke(c, 6.0, fine));
            out.push(Shape::line(vec![pos2(c.x, c.y - 3.6), c, pos2(c.x + 2.6, c.y + 1.4)], fine));
        }
        Icon::History => {
            // Most of a clock face, open at the left, with an arrowhead
            // turning it back (counter-clockwise).
            let (radius, a0) = (5.8, PI * 0.92);
            out.push(Shape::line(arc(c, radius, a0, a0 + PI * 1.62), fine));
            let start = c + radius * vec2(a0.cos(), a0.sin());
            let tangent = vec2(-a0.sin(), a0.cos());
            let normal = vec2(a0.cos(), a0.sin());
            out.push(Shape::convex_polygon(
                vec![start - tangent * 2.6, start + normal * 2.2 + tangent * 0.6, start - normal * 2.2 + tangent * 0.6],
                color,
                Stroke::NONE,
            ));
            out.push(Shape::line(vec![pos2(c.x, c.y - 3.2), c, pos2(c.x + 2.3, c.y + 1.3)], fine));
        }
        Icon::Table => {
            let t = Rect::from_min_max(pos2(r.left() + 0.8, r.top() + 2.0), pos2(r.right() - 0.8, r.bottom() - 2.0));
            out.push(Shape::rect_stroke(t, 1.5, fine, StrokeKind::Inside));
            out.push(Shape::line_segment([pos2(t.left(), t.top() + 3.4), pos2(t.right(), t.top() + 3.4)], fine));
            out.push(Shape::line_segment([pos2(t.left(), c.y + 1.9), pos2(t.right(), c.y + 1.9)], fine));
            out.push(Shape::line_segment([pos2(c.x, t.top()), pos2(c.x, t.bottom())], fine));
        }
        Icon::CodeBlock => {
            let b = Rect::from_min_max(pos2(r.left() + 0.6, r.top() + 1.5), pos2(r.right() - 0.6, r.bottom() - 1.5));
            out.push(Shape::rect_stroke(b, 2.0, fine, StrokeKind::Inside));
            out.push(Shape::line(vec![pos2(c.x - 1.6, c.y - 2.6), pos2(c.x - 4.0, c.y), pos2(c.x - 1.6, c.y + 2.6)], fine));
            out.push(Shape::line(vec![pos2(c.x + 1.6, c.y - 2.6), pos2(c.x + 4.0, c.y), pos2(c.x + 1.6, c.y + 2.6)], fine));
        }
        Icon::Divider => {
            rule(&mut out, c.y, r.left() + 0.5, r.right() - 0.5);
            for y in [r.top() + 2.5, r.bottom() - 2.5] {
                out.push(Shape::line_segment([pos2(r.left() + 3.0, y), pos2(r.right() - 3.0, y)], Stroke::new(1.0, color.gamma_multiply(0.45))));
            }
        }
        Icon::Image => {
            let frame = Rect::from_min_max(pos2(r.left() + 0.6, r.top() + 1.8), pos2(r.right() - 0.6, r.bottom() - 1.8));
            out.push(Shape::rect_stroke(frame, 1.5, fine, StrokeKind::Inside));
            let base = frame.bottom() - 1.8;
            out.push(Shape::line(
                vec![pos2(frame.left() + 1.6, base), pos2(c.x - 1.4, c.y - 0.4), pos2(c.x + 1.0, base - 2.0), pos2(c.x + 2.6, base - 3.4), pos2(frame.right() - 1.6, base)],
                fine,
            ));
            out.push(Shape::circle_filled(pos2(frame.right() - 3.2, frame.top() + 3.0), 1.1, color));
        }
        Icon::ArrowUp | Icon::ArrowDown => {
            let dir = if icon == Icon::ArrowUp { -1.0 } else { 1.0 };
            out.push(Shape::line_segment([pos2(c.x, c.y - 5.0 * dir), pos2(c.x, c.y + 5.0 * dir)], stroke));
            out.push(Shape::line(
                vec![pos2(c.x - 3.5, c.y + 1.5 * dir), pos2(c.x, c.y + 5.0 * dir), pos2(c.x + 3.5, c.y + 1.5 * dir)],
                stroke,
            ));
        }
        Icon::Drawing => {
            // A pencil pointing down to the left.
            let (tip, end) = (pos2(r.left() + 1.0, r.bottom() - 1.0), pos2(r.right() - 1.6, r.top() + 1.6));
            let along = (end - tip).normalized();
            let side = vec2(-along.y, along.x) * 2.1;
            let neck = tip + along * 4.2;
            out.push(Shape::closed_line(vec![tip, neck + side, end + side, end - side, neck - side], fine));
            out.push(Shape::line_segment([end - along * 2.6 + side, end - along * 2.6 - side], fine));
        }
        Icon::Highlighter => {
            // A wide tip over the mark it leaves.
            let (low, end) = (pos2(c.x - 2.4, c.y + 1.6), pos2(r.right() - 2.2, r.top() + 2.2));
            let along = (end - low).normalized();
            let side = vec2(-along.y, along.x) * 2.6;
            out.push(Shape::closed_line(vec![low + side, end + side, end - side, low - side], fine));
            out.push(Shape::line_segment([low + side - along * 1.6, low - side - along * 1.6], stroke));
            out.push(Shape::line_segment([pos2(r.left() + 0.5, r.bottom() - 1.0), pos2(r.right() - 2.0, r.bottom() - 1.0)], Stroke::new(2.0, color.gamma_multiply(0.6))));
        }
        Icon::Eraser => {
            let along = vec2(1.0, -1.0).normalized();
            let side = vec2(-along.y, along.x) * 3.0;
            let (low, end) = (c + vec2(0.0, -0.6) - along * 4.2, c + vec2(0.0, -0.6) + along * 4.6);
            out.push(Shape::closed_line(vec![low + side, end + side, end - side, low - side], fine));
            let cut = low + along * 3.4;
            out.push(Shape::line_segment([cut + side, cut - side], fine));
            out.push(Shape::line_segment([pos2(c.x - 1.0, r.bottom() - 0.8), pos2(r.right() - 0.5, r.bottom() - 0.8)], fine));
        }
        Icon::Pointer => {
            let at = r.min + vec2(3.0, 1.0);
            let points = [(0.0, 0.0), (0.0, 10.6), (2.7, 8.2), (4.6, 12.2), (6.4, 11.3), (4.6, 7.5), (8.0, 7.3)];
            out.push(Shape::closed_line(points.map(|(x, y)| at + vec2(x, y)).to_vec(), fine));
        }
        Icon::Line => {
            out.push(Shape::line_segment([pos2(r.left() + 1.5, r.bottom() - 1.5), pos2(r.right() - 1.5, r.top() + 1.5)], stroke));
        }
        Icon::Arrow => {
            let end = pos2(r.right() - 1.5, r.top() + 1.5);
            out.push(Shape::line_segment([pos2(r.left() + 1.5, r.bottom() - 1.5), end], stroke));
            out.push(Shape::line(vec![end + vec2(-6.0, 0.0), end, end + vec2(0.0, 6.0)], stroke));
        }
        Icon::Square | Icon::RoundSquare => {
            let round = if icon == Icon::Square { 0 } else { 4 };
            out.push(Shape::rect_stroke(r.shrink2(vec2(0.8, 2.0)), round, stroke, StrokeKind::Inside));
        }
        Icon::Circle => out.push(Shape::circle_stroke(c, 5.6, stroke)),
        Icon::Triangle => {
            let points = vec![pos2(c.x, r.top() + 1.4), pos2(r.right() - 0.8, r.bottom() - 1.8), pos2(r.left() + 0.8, r.bottom() - 1.8)];
            out.push(Shape::closed_line(points, stroke));
        }
        Icon::Diamond => {
            let points = vec![pos2(c.x, r.top() + 0.8), pos2(r.right() - 0.8, c.y), pos2(c.x, r.bottom() - 0.8), pos2(r.left() + 0.8, c.y)];
            out.push(Shape::closed_line(points, stroke));
        }
        Icon::Play | Icon::Skip => {
            let offset = if icon == Icon::Skip { -2.0 } else { 0.0 };
            let points = vec![c + vec2(offset - 3.5, -5.0), c + vec2(offset + 5.0, 0.0), c + vec2(offset - 3.5, 5.0)];
            out.push(Shape::convex_polygon(points, color, Stroke::NONE));
            if icon == Icon::Skip {
                out.push(Shape::line_segment([c + vec2(5.0, -5.0), c + vec2(5.0, 5.0)], stroke));
            }
        }
        Icon::Pause => {
            for x in [-2.5, 2.5] {
                out.push(Shape::rect_filled(Rect::from_center_size(c + vec2(x, 0.0), vec2(2.5, 10.0)), 0.5, color));
            }
        }
        Icon::Stop => out.push(Shape::rect_filled(Rect::from_center_size(c, egui::Vec2::splat(9.0)), 1.5, color)),
        Icon::Timer => {
            let face = c + vec2(0.0, 1.0);
            out.push(Shape::circle_stroke(face, 5.4, fine));
            out.push(Shape::line_segment([pos2(c.x - 1.8, r.top() + 0.6), pos2(c.x + 1.8, r.top() + 0.6)], stroke));
            out.push(Shape::line_segment([face, face + vec2(2.2, -2.6)], fine));
        }
    }
    out
}

/// Small disclosure chevron used by collapsible rows.
pub fn disclosure(painter: &Painter, c: Pos2, open: bool, color: Color32) {
    let point = |x, y| c + if open { vec2(x, y) } else { vec2(y, x) };
    painter.add(Shape::line(vec![point(-3.5, -1.8), point(0.0, 1.7), point(3.5, -1.8)], Stroke::new(1.4, color)));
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
        Some(crate::theme::selected_fill(v))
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
    flat_button_paint(ui, rect, response, selected, label)
}

fn flat_button_paint(ui: &Ui, rect: Rect, response: Response, selected: bool, label: &str) -> (Response, Color32) {
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label));
    let (fill, fg) = colors(ui, &response, selected);
    if let Some(fill) = fill.filter(|_| ui.is_rect_visible(rect)) {
        ui.painter().rect_filled(rect, crate::theme::radius(), fill);
    }
    (response, fg)
}

/// A flat square button showing a painted icon. `tip` names the action.
pub fn button(ui: &mut Ui, icon: Icon, selected: bool, tip: &str) -> Response {
    let (response, fg) = flat_button(ui, vec2(ICON_W, BUTTON_H), selected, tip);
    paint(ui.painter(), response.rect.center(), icon, fg);
    response.on_hover_text(tip)
}

/// [`button`] with a fixed widget id, for controls that tests or other code
/// need to find again.
pub fn button_with_id(ui: &mut Ui, id: egui::Id, icon: Icon, selected: bool, tip: &str) -> Response {
    let rect = ui.allocate_space(vec2(ICON_W, BUTTON_H)).1;
    let response = ui.interact(rect, id, Sense::click());
    let (response, fg) = flat_button_paint(ui, rect, response, selected, tip);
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

/// Width of a [`menu_arrow`].
pub const ARROW_W: f32 = 16.0;

/// The narrow arrow beside a button that opens the button's menu.
pub fn menu_arrow(ui: &mut Ui, tip: &str) -> Response {
    let (response, fg) = flat_button(ui, vec2(ARROW_W, BUTTON_H), false, tip);
    paint(ui.painter(), response.rect.center(), Icon::Chevron, fg);
    response.on_hover_text(tip)
}

/// A small, frameless icon button for controls inside a row (remove a tag,
/// delete a subtask). `color` is its resting colour.
pub fn small_button(ui: &mut Ui, icon: Icon, color: Color32, tip: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), tip));
    if ui.is_rect_visible(rect) {
        let active = response.hovered() || response.has_focus();
        if active {
            ui.painter().rect_filled(rect, crate::theme::radius(), ui.visuals().widgets.hovered.weak_bg_fill);
        }
        let tint = if active { ui.visuals().strong_text_color() } else { color };
        paint_sized(ui.painter(), rect.center(), icon, tint, 10.0);
    }
    response.on_hover_text(tip)
}

/// A standard button with a painted icon before its label.
pub fn labeled_button(ui: &mut Ui, icon: Icon, text: impl Into<egui::WidgetText>) -> Response {
    let id = ui.next_auto_id().with("icon");
    let out = egui::Button::new((egui::Atom::custom(id, vec2(BOX, BOX)), text.into())).atom_ui(ui);
    if let Some(rect) = out.rect(id) {
        let color = ui.style().interact(&out.response).text_color();
        paint(ui.painter(), rect.center(), icon, color);
    }
    out.response
}

/// Room for an icon at the start of a button's label; paint it with
/// [`paint_leading`] once the button (for example a menu button) is added.
pub fn slot(ui: &Ui) -> egui::Atom<'static> {
    egui::Atom::custom(ui.next_auto_id().with("icon_slot"), vec2(BOX, BOX))
}

/// Paint `icon` into the [`slot`] at the start of an added button.
pub fn paint_leading(ui: &Ui, response: &Response, icon: Icon, color: Color32) {
    let x = response.rect.left() + ui.spacing().button_padding.x + BOX / 2.0;
    paint(ui.painter(), pos2(x, response.rect.center().y), icon, color);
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

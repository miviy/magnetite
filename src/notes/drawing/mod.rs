//! Drawings in notes. A drawing is an ordinary PNG picture that also holds
//! its strokes, shapes and text, so any app shows it and Magnetite can go on
//! editing it.
//!
//! - this file: what a drawing is made of.
//! - `file`: reading and writing it inside a PNG. The file is untrusted.
//! - `raster`: turning it into pixels, on the canvas and in the picture.
//! - `board`: editing it: undo, selecting, erasing. No interface.
//! - `ui`: the canvas window.
//! - `session`: opening, saving, and the unfinished drawing kept on disk.

pub mod board;
pub mod file;
pub mod raster;
pub mod session;
pub mod ui;

use std::sync::Arc;

use eframe::egui::{pos2, vec2, Pos2, Rect, Vec2};

/// The smallest and largest side of a canvas, in points.
pub const MIN_SIDE: f32 = 50.0;
pub const MAX_SIDE: f32 = 2400.0;
/// Line width, in points.
pub const WIDTH: std::ops::RangeInclusive<f32> = 0.5..=60.0;
/// Text size, in points.
pub const TEXT_SIZE: std::ops::RangeInclusive<f32> = 6.0..=120.0;
/// Most items, points in all of them, and characters of text in all of them.
pub const MAX_ITEMS: usize = 20_000;
pub const MAX_POINTS: usize = 400_000;
pub const MAX_TEXT: usize = 50_000;
/// Nothing is farther from the canvas's corner than this.
const FAR: f32 = 10_000.0;

/// Red, green, blue and opacity, not premultiplied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    pub const BLACK: Rgba = Rgba([0x1f, 0x1f, 0x24, 255]);
    pub const WHITE: Rgba = Rgba([255, 255, 255, 255]);

    /// `#rrggbb` or `#rrggbbaa`.
    pub fn parse(s: &str) -> Option<Self> {
        let hex = s.strip_prefix('#').filter(|h| matches!(h.len(), 6 | 8) && h.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let part = |i: usize| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok());
        Some(Self([part(0)?, part(2)?, part(4)?, part(6).unwrap_or(255)]))
    }

    pub fn hex(self) -> String {
        let [r, g, b, a] = self.0;
        if a == 255 {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        }
    }

    pub fn opacity(self, a: u8) -> Self {
        let [r, g, b, _] = self.0;
        Self([r, g, b, a])
    }

    pub fn color(self) -> eframe::egui::Color32 {
        let [r, g, b, a] = self.0;
        eframe::egui::Color32::from_rgba_unmultiplied(r, g, b, a)
    }

    /// Whether black shows on it better than white.
    pub fn is_light(self) -> bool {
        let [r, g, b, _] = self.0.map(f32::from);
        0.299 * r + 0.587 * g + 0.114 * b > 140.0
    }
}

/// What is printed on the paper.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pattern {
    #[default]
    Blank,
    Dots,
    Grid,
    Lines,
}

impl Pattern {
    pub const ALL: [Pattern; 4] = [Pattern::Blank, Pattern::Dots, Pattern::Grid, Pattern::Lines];
    /// Between two dots or lines, in points.
    pub const STEP: f32 = 24.0;

    pub fn id(self) -> &'static str {
        match self {
            Self::Blank => "blank",
            Self::Dots => "dots",
            Self::Grid => "grid",
            Self::Lines => "lines",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Blank => "Blank",
            Self::Dots => "Dots",
            Self::Grid => "Grid",
            Self::Lines => "Lines",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|p| p.id() == id).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dash {
    #[default]
    Solid,
    Dashed,
    Dotted,
}

impl Dash {
    pub const ALL: [Dash; 3] = [Dash::Solid, Dash::Dashed, Dash::Dotted];

    pub fn id(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Dashed => "dashed",
            Self::Dotted => "dotted",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Solid => "Solid",
            Self::Dashed => "Dashed",
            Self::Dotted => "Dotted",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|d| d.id() == id).unwrap_or_default()
    }
}

/// A closed shape inside its rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Rect,
    Round,
    Ellipse,
    Triangle,
    Diamond,
}

impl Form {
    pub const ALL: [Form; 5] = [Form::Rect, Form::Round, Form::Ellipse, Form::Triangle, Form::Diamond];

    pub fn id(self) -> &'static str {
        match self {
            Self::Rect => "rect",
            Self::Round => "round",
            Self::Ellipse => "ellipse",
            Self::Triangle => "triangle",
            Self::Diamond => "diamond",
        }
    }

    /// Its corners (or a smooth outline) in `r`, the last joining the first.
    pub fn outline(self, r: Rect) -> Vec<Pos2> {
        let c = r.center();
        match self {
            Self::Rect => vec![r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()],
            Self::Triangle => vec![pos2(c.x, r.top()), r.right_bottom(), r.left_bottom()],
            Self::Diamond => vec![pos2(c.x, r.top()), pos2(r.right(), c.y), pos2(c.x, r.bottom()), pos2(r.left(), c.y)],
            Self::Ellipse => arc(c, r.size() / 2.0, 0.0, 96).collect(),
            Self::Round => {
                let radius = (r.size().min_elem() * 0.2).min(16.0);
                let inner = r.shrink(radius);
                let quarter = std::f32::consts::FRAC_PI_2;
                let corners = [inner.right_bottom(), inner.left_bottom(), inner.left_top(), inner.right_top()];
                corners.into_iter().enumerate().flat_map(|(i, c)| arc(c, Vec2::splat(radius), quarter * i as f32, 32).take(9)).collect()
            }
        }
    }
}

/// `n` points around an ellipse, from the angle `from`.
fn arc(center: Pos2, radius: Vec2, from: f32, n: usize) -> impl Iterator<Item = Pos2> {
    (0..n).map(move |i| {
        let (sin, cos) = (from + std::f32::consts::TAU * i as f32 / n as f32).sin_cos();
        center + vec2(cos * radius.x, sin * radius.y)
    })
}

/// A point of a pen stroke: where, and how much of the pen's width is there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dot {
    pub at: Pos2,
    /// 1 = the whole width.
    pub press: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// A pen or highlighter stroke, drawn as a smooth curve.
    Ink(Vec<Dot>),
    Line {
        from: Pos2,
        to: Pos2,
        /// An arrowhead at the start, and at the end.
        heads: [bool; 2],
    },
    Form(Form, Rect),
    Text {
        at: Pos2,
        size: f32,
        text: String,
        /// The room it takes, measured with the fonts in use here.
        extent: Vec2,
    },
}

/// One thing in a drawing.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub shape: Shape,
    pub color: Rgba,
    /// Of its lines, in points.
    pub width: f32,
    pub dash: Dash,
    pub fill: Option<Rgba>,
}

impl Item {
    /// All it draws lies inside.
    pub fn bounds(&self) -> Rect {
        let half = self.width / 2.0;
        match &self.shape {
            Shape::Ink(dots) => dots.iter().fold(Rect::NOTHING, |r, d| r.union(Rect::from_min_max(d.at, d.at))).expand(half),
            Shape::Line { from, to, heads } => {
                let head = if heads[0] || heads[1] { head_size(self.width) } else { 0.0 };
                Rect::from_two_pos(*from, *to).expand(half.max(head))
            }
            Shape::Form(_, r) => r.expand(half),
            // Letters can reach a little out of their line.
            Shape::Text { at, extent, size, .. } => Rect::from_min_size(*at, *extent).expand(size * 0.2),
        }
    }

    /// The rectangle its handles are on.
    pub fn frame(&self) -> Rect {
        match &self.shape {
            Shape::Ink(dots) => dots.iter().fold(Rect::NOTHING, |r, d| r.union(Rect::from_min_max(d.at, d.at))),
            Shape::Line { from, to, .. } => Rect::from_two_pos(*from, *to),
            Shape::Form(_, r) => *r,
            Shape::Text { at, extent, .. } => Rect::from_min_size(*at, *extent),
        }
    }

    /// The same item where `map` puts each of its points.
    fn mapped(&self, map: impl Fn(Pos2) -> Pos2, text_scale: f32) -> Item {
        let map = |p: Pos2| clamp(map(p));
        let shape = match &self.shape {
            Shape::Ink(dots) => Shape::Ink(dots.iter().map(|d| Dot { at: map(d.at), ..*d }).collect()),
            Shape::Line { from, to, heads } => Shape::Line { from: map(*from), to: map(*to), heads: *heads },
            Shape::Form(form, r) => Shape::Form(*form, Rect::from_two_pos(map(r.min), map(r.max))),
            Shape::Text { at, size, text, extent } => {
                let new = (size * text_scale).clamp(*TEXT_SIZE.start(), *TEXT_SIZE.end());
                Shape::Text { at: map(*at), size: new, text: text.clone(), extent: *extent * (new / size) }
            }
        };
        Item { shape, ..self.clone() }
    }

    pub fn moved(&self, by: Vec2) -> Item {
        self.mapped(|p| p + by, 1.0)
    }

    /// Stretched from the rectangle `from` to `to` (which may be mirrored).
    pub fn stretched(&self, from: Rect, to: Rect) -> Item {
        let ratio = |to: f32, from: f32| if from.abs() < 0.01 { 1.0 } else { to / from };
        let scale = vec2(ratio(to.width(), from.width()), ratio(to.height(), from.height()));
        self.mapped(|p| to.min + (p - from.min) * scale, scale.y.abs())
    }

    /// Whether a pointer `reach` points around `p` is on it.
    pub fn is_at(&self, p: Pos2, reach: f32) -> bool {
        self.is_on_way(&[p], reach)
    }

    /// Whether a pointer `reach` points around any of `way` is on it.
    pub fn is_on_way(&self, way: &[Pos2], reach: f32) -> bool {
        let far = self.bounds().expand(reach);
        if !way.iter().any(|p| far.contains(*p)) {
            return false;
        }
        // The curve that is seen, which leaves the points it was made from.
        let curve = match &self.shape {
            Shape::Ink(dots) => raster::smooth(dots),
            _ => Vec::new(),
        };
        way.iter().any(|p| self.touches(&curve, *p, reach))
    }

    fn touches(&self, curve: &[Dot], p: Pos2, reach: f32) -> bool {
        let reach = reach + self.width / 2.0;
        let on = |pair: &[Pos2]| near(p, pair[0], pair[1]) <= reach;
        match &self.shape {
            Shape::Ink(_) => match curve {
                [one] => one.at.distance(p) <= reach,
                _ => curve.windows(2).any(|d| near(p, d[0].at, d[1].at) <= reach),
            },
            Shape::Line { from, to, .. } => on(&[*from, *to]),
            Shape::Form(form, r) => {
                if !r.expand(reach).contains(p) {
                    return false;
                }
                let mut outline = form.outline(*r);
                let inside = self.fill.is_some() && outline.iter().enumerate().filter(|(i, a)| {
                    let b = outline[(i + 1) % outline.len()];
                    (a.y <= p.y) != (b.y <= p.y) && p.x < a.x + (b.x - a.x) * (p.y - a.y) / (b.y - a.y)
                }).count() % 2 == 1;
                outline.extend(outline.first().copied());
                inside || outline.windows(2).any(on)
            }
            Shape::Text { at, extent, .. } => Rect::from_min_size(*at, *extent).expand(reach - self.width / 2.0).contains(p),
        }
    }

    /// How many its file writes.
    fn points(&self) -> usize {
        match &self.shape {
            Shape::Ink(dots) => dots.len(),
            Shape::Line { .. } | Shape::Form(..) => 2,
            Shape::Text { .. } => 1,
        }
    }

    fn letters(&self) -> usize {
        match &self.shape {
            Shape::Text { text, .. } => text.len(),
            _ => 0,
        }
    }
}

/// How long an arrowhead is on a line `width` wide.
pub fn head_size(width: f32) -> f32 {
    width * 2.5 + 6.0
}

/// How far `p` is from the line `a`-`b`.
fn near(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let (ap, ab) = (p - a, b - a);
    let length = ab.length_sq();
    let t = if length > 0.0 { (ap.dot(ab) / length).clamp(0.0, 1.0) } else { 0.0 };
    (ap - ab * t).length()
}

fn clamp(p: Pos2) -> Pos2 {
    let one = |v: f32| if v.is_finite() { v.clamp(-FAR, FAR) } else { 0.0 };
    pos2(one(p.x), one(p.y))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paper {
    /// Clear shows the page behind the picture.
    pub color: Rgba,
    pub pattern: Pattern,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drawing {
    /// Makes the file of each drawing its own, so two that look the same
    /// never share one and changing one never changes the other.
    pub id: u64,
    /// The canvas, in points.
    pub size: Vec2,
    pub paper: Paper,
    /// From the back to the front. Shared with the undo history.
    pub items: Vec<Arc<Item>>,
}

impl Drawing {
    pub fn new(size: Vec2, paper: Paper) -> Self {
        Self { id: new_id(), size: clean_size(size), paper, items: Vec::new() }
    }

    pub fn canvas(&self) -> Rect {
        Rect::from_min_size(Pos2::ZERO, self.size)
    }

    /// The part of the canvas the picture shows: all of it, or with `trim`
    /// what is drawn on and a little around it.
    pub fn shown(&self, trim: bool) -> Rect {
        let drawn = self.items.iter().fold(Rect::NOTHING, |r, i| r.union(i.bounds())).intersect(self.canvas());
        if !trim || !drawn.is_positive() {
            return self.canvas();
        }
        let r = drawn.expand(12.0).intersect(self.canvas());
        Rect::from_min_max(r.min.floor(), r.max.ceil()).intersect(self.canvas())
    }

    /// Whether `new` items still fit, in place of `old` if one is named: by
    /// the limits its file is read with, so what is drawn can be opened.
    pub fn takes<'a>(&self, old: Option<usize>, new: impl IntoIterator<Item = &'a Item>) -> bool {
        let count = |(n, p, l), i: &Item| (n + 1, p + i.points(), l + i.letters());
        let kept = self.items.iter().enumerate().filter(|(i, _)| Some(*i) != old).fold((0, 0, 0), |sum, (_, i)| count(sum, i));
        let (items, points, letters) = new.into_iter().fold(kept, count);
        items <= MAX_ITEMS && points <= MAX_POINTS && letters <= MAX_TEXT
    }
}

pub fn clean_size(size: Vec2) -> Vec2 {
    let one = |v: f32| if v.is_finite() { v.round().clamp(MIN_SIDE, MAX_SIDE) } else { MIN_SIDE };
    vec2(one(size.x), one(size.y))
}

/// A number no other drawing has.
fn new_id() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

//! Turning a drawing into pixels. The canvas shows the same pixels the
//! picture is saved with, so a drawing never looks different once inserted.
//!
//! Each item is a mask (how much of each pixel it covers) that is then
//! coloured, so a see-through stroke that crosses itself stays even. Only
//! the part that changed is drawn again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use eframe::egui::{
    epaint::text::{FontDefinitions, Fonts, LayoutJob, TextFormat, TextOptions},
    pos2, vec2, Color32, ColorImage, FontId, Pos2, Rect, Vec2,
};

use super::{head_size, Dash, Dot, Drawing, Item, Pattern, Rgba, Shape};

/// Most pixels of a picture or canvas.
const MAX_PIXELS: f32 = 16_000_000.0;
/// Longest side in pixels, where a graphics card allows more.
const MAX_PX_SIDE: usize = 8192;

/// Pixels for each point: `wanted`, or fewer for a canvas too large for it.
pub fn scale_for(size: Vec2, wanted: f32, max_side: usize) -> f32 {
    let side = max_side.min(MAX_PX_SIDE) as f32;
    wanted.min(side / size.max_elem()).min((MAX_PIXELS / size.x / size.y).sqrt())
}

/// A rectangle of whole pixels: `x0..x1`, `y0..y1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Area {
    pub fn width(self) -> usize {
        self.x1.saturating_sub(self.x0)
    }

    pub fn height(self) -> usize {
        self.y1.saturating_sub(self.y0)
    }

    fn is_empty(self) -> bool {
        self.width() == 0 || self.height() == 0
    }

    fn intersect(self, o: Area) -> Area {
        Area { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }
}

/// Writes text with the fonts Magnetite uses for notes, in an atlas of its
/// own: large letters would fill the one the window is drawn with.
pub struct Letters {
    fonts: Fonts,
}

impl Letters {
    pub fn new(definitions: FontDefinitions) -> Self {
        Self { fonts: Fonts::new(Self::options(), definitions) }
    }

    fn options() -> TextOptions {
        // A letter may be 8 em, at 120 pt and 3 pixels a point.
        TextOptions { max_texture_side: 4096, ..Default::default() }
    }

    fn layout(&mut self, text: &str, px: f32) -> Arc<eframe::egui::Galley> {
        // Forget old layouts, and start the atlas again when it is filling.
        self.fonts.begin_pass(Self::options());
        let format = TextFormat { font_id: FontId::new(px, crate::theme::note_family()), color: Color32::WHITE, ..Default::default() };
        let mut job = LayoutJob::single_section(text.to_owned(), format);
        job.wrap.max_width = f32::INFINITY;
        self.fonts.with_pixels_per_point(1.0).layout_job(job)
    }

    /// The room `text` takes at `size` points.
    pub fn measure(&mut self, text: &str, size: f32) -> Vec2 {
        // At a size with whole pixels, so it is the same at every scale.
        self.layout(text, size * 2.0).size() / 2.0
    }

    /// Measure the texts of a drawing just read, whose file doesn't say.
    pub fn measure_all(&mut self, drawing: &mut Drawing) {
        for item in &mut drawing.items {
            if matches!(item.shape, Shape::Text { .. }) {
                if let Shape::Text { size, text, extent, .. } = &mut Arc::make_mut(item).shape {
                    *extent = self.measure(text, *size);
                }
            }
        }
    }
}

/// The items' pixels, without the paper.
pub struct Layer {
    pub width: usize,
    pub height: usize,
    /// Pixels for each point.
    pub scale: f32,
    pixels: Vec<Color32>,
    mask: Vec<u8>,
}

impl Layer {
    pub fn new(size: Vec2, scale: f32) -> Self {
        let side = |v: f32| ((v * scale).round() as usize).max(1);
        let (width, height) = (side(size.x), side(size.y));
        Self { width, height, scale, pixels: vec![Color32::TRANSPARENT; width * height], mask: Vec::new() }
    }

    fn all(&self) -> Area {
        Area { x0: 0, y0: 0, x1: self.width, y1: self.height }
    }

    /// The pixels `r` (in points) touches.
    pub fn area(&self, r: Rect) -> Area {
        let edge = |v: f32, max: usize| if v.is_finite() { v.clamp(0.0, max as f32) as usize } else { 0 };
        if !r.is_finite() || r.is_negative() {
            return Area { x0: 0, y0: 0, x1: 0, y1: 0 };
        }
        let (min, max) = (r.min.to_vec2() * self.scale, r.max.to_vec2() * self.scale);
        Area {
            x0: edge((min.x - 1.0).floor(), self.width),
            y0: edge((min.y - 1.0).floor(), self.height),
            x1: edge((max.x + 1.0).ceil(), self.width),
            y1: edge((max.y + 1.0).ceil(), self.height),
        }
    }

    /// Draw `items` again inside `area`. Stops early once `stop` is set.
    pub fn draw<'a>(&mut self, items: impl Iterator<Item = &'a Item>, area: Area, letters: &mut Letters, stop: Option<&AtomicBool>) {
        for y in area.y0..area.y1 {
            let row = y * self.width;
            self.pixels[row + area.x0..row + area.x1].fill(Color32::TRANSPARENT);
        }
        for item in items {
            if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                return;
            }
            let part = area.intersect(self.area(item.bounds()));
            if !part.is_empty() {
                self.item(item, part, letters, stop);
            }
        }
    }

    pub fn draw_all(&mut self, drawing: &Drawing, letters: &mut Letters, stop: Option<&AtomicBool>) {
        self.draw(drawing.items.iter().map(|i| &**i), self.all(), letters, stop);
    }

    pub fn image(&self, area: Area) -> ColorImage {
        let mut pixels = Vec::with_capacity(area.width() * area.height());
        for y in area.y0..area.y1 {
            pixels.extend_from_slice(&self.pixels[y * self.width + area.x0..y * self.width + area.x1]);
        }
        ColorImage::new([area.width(), area.height()], pixels)
    }

    fn item(&mut self, item: &Item, area: Area, letters: &mut Letters, stop: Option<&AtomicBool>) {
        let mut mask = Mask { cover: std::mem::take(&mut self.mask), area, stop };
        mask.clear();
        let px = |p: Pos2| (p.to_vec2() * self.scale).to_pos2();
        let half = item.width / 2.0 * self.scale;
        match &item.shape {
            Shape::Ink(dots) => {
                let dots: Vec<Dot> = dots.iter().map(|d| Dot { at: px(d.at), press: d.press * half }).collect();
                mask.path(&smooth(&dots), item.dash, half * 2.0);
            }
            Shape::Line { from, to, heads } => {
                let (mut from, mut to) = (px(*from), px(*to));
                let length = from.distance(to);
                let along = (to - from).normalized();
                let head = (head_size(item.width) * self.scale).min(if heads[0] && heads[1] { length / 2.0 } else { length });
                let (tip, tail) = (to, from);
                // The line ends inside the head, so its end doesn't show past the tip.
                if heads[1] {
                    mask.head(tip, along, head);
                    to -= along * head * 0.7;
                }
                if heads[0] {
                    mask.head(tail, -along, head);
                    from += along * head * 0.7;
                }
                if length > 0.0 || !(heads[0] || heads[1]) {
                    mask.path(&[from, to].map(|at| Dot { at, press: half }), item.dash, half * 2.0);
                }
            }
            Shape::Form(form, r) => {
                let mut outline: Vec<Pos2> = form.outline(*r).into_iter().map(px).collect();
                if let Some(fill) = item.fill.filter(|f| f.0[3] > 0) {
                    mask.convex(&outline);
                    self.colour(&mask, fill);
                    mask.clear();
                }
                outline.extend(outline.first().copied());
                let dots: Vec<Dot> = outline.into_iter().map(|at| Dot { at, press: half }).collect();
                mask.path(&dots, item.dash, half * 2.0);
            }
            Shape::Text { at, size, text, .. } => {
                let galley = letters.layout(text, size * self.scale);
                mask.letters(&galley, px(*at), letters.fonts.texture_atlas().image());
            }
        }
        self.colour(&mask, item.color);
        self.mask = mask.cover;
    }

    /// Put `color` over the pixels where `mask` is.
    fn colour(&mut self, mask: &Mask<'_>, color: Rgba) {
        let color = color.color();
        let area = mask.area;
        for (y, cover) in (area.y0..area.y1).zip(mask.cover.chunks_exact(area.width())) {
            let row = &mut self.pixels[y * self.width + area.x0..y * self.width + area.x1];
            for (pixel, &c) in row.iter_mut().zip(cover) {
                match c {
                    0 => {}
                    255 => *pixel = pixel.blend(color),
                    c => *pixel = pixel.blend(times(color, c)),
                }
            }
        }
    }
}

/// `color` (premultiplied) `cover` / 255 as strong.
fn times(color: Color32, cover: u8) -> Color32 {
    let one = |v: u8| ((u32::from(v) * u32::from(cover) + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(one(color.r()), one(color.g()), one(color.b()), one(color.a()))
}

/// How much of each pixel in `area` something covers.
struct Mask<'a> {
    cover: Vec<u8>,
    area: Area,
    stop: Option<&'a AtomicBool>,
}

impl Mask<'_> {
    fn clear(&mut self) {
        self.cover.clear();
        self.cover.resize(self.area.width() * self.area.height(), 0);
    }

    fn row(&mut self, y: usize) -> &mut [u8] {
        let width = self.area.width();
        let at = (y - self.area.y0) * width;
        &mut self.cover[at..at + width]
    }

    /// The whole pixels from `min` to `max` along one side of the area.
    fn span(min: f32, max: f32, from: usize, to: usize) -> std::ops::Range<usize> {
        let from_px = (min.floor().max(from as f32) as usize).min(to);
        let to_px = (max.ceil().max(from as f32) as usize).min(to);
        from_px..to_px
    }

    /// A line through `dots`, whose `press` is half its width there.
    fn path(&mut self, dots: &[Dot], dash: Dash, width: f32) {
        if let [one] = dots {
            return self.stroke(*one, *one);
        }
        let (on, off) = match dash {
            Dash::Solid => {
                for pair in dots.windows(2) {
                    if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                        return;
                    }
                    self.stroke(pair[0], pair[1]);
                }
                return;
            }
            Dash::Dashed => (width * 2.0 + 4.0, width * 2.0 + 4.0),
            Dash::Dotted => (0.0, width * 2.0 + 1.0),
        };
        // `left` of the current dash (or gap, when `gap`).
        let (mut left, mut gap) = (on, false);
        for pair in dots.windows(2) {
            if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                return;
            }
            let (a, b) = (pair[0], pair[1]);
            let length = a.at.distance(b.at);
            let at = |along: f32| {
                let t = if length > 0.0 { along / length } else { 0.0 };
                Dot { at: a.at.lerp(b.at, t), press: a.press + (b.press - a.press) * t }
            };
            let mut done = 0.0;
            loop {
                let end = (done + left).min(length);
                if !gap {
                    self.stroke(at(done), at(end));
                }
                left -= end - done;
                done = end;
                if left > 0.0 {
                    break; // the rest goes on in the next piece
                }
                gap = !gap;
                left = if gap { off } else { on };
                if done >= length && gap {
                    break;
                }
            }
        }
    }

    /// A round-ended line from `a` to `b`, as wide at each as its `press`.
    fn stroke(&mut self, a: Dot, b: Dot) {
        let reach = a.press.max(b.press) + 1.0;
        let (step, area) = (b.at - a.at, self.area);
        let length = step.length_sq();
        let (top, bottom) = (a.at.y.min(b.at.y) - reach, a.at.y.max(b.at.y) + reach);
        let ends = (a.at.x.min(b.at.x) - reach, a.at.x.max(b.at.x) + reach);
        if ends.1 < area.x0 as f32 || ends.0 > area.x1 as f32 {
            return;
        }
        for y in Self::span(top, bottom, area.y0, area.y1) {
            let cy = y as f32 + 0.5;
            // The part of the line near this row, so a long slanted line
            // looks only at the pixels beside it.
            let (mut x0, mut x1) = ends;
            if step.y.abs() > 0.01 {
                let near = |y: f32| a.at.x + step.x * ((y - a.at.y) / step.y).clamp(0.0, 1.0);
                let (p, q) = (near(cy - reach), near(cy + reach));
                (x0, x1) = (p.min(q) - reach, p.max(q) + reach);
            }
            let span = Self::span(x0, x1, area.x0, area.x1);
            let row = &mut self.row(y)[span.start - area.x0..span.end - area.x0];
            for (x, cover) in span.zip(row) {
                if *cover == 255 {
                    continue;
                }
                let p = vec2(x as f32 + 0.5 - a.at.x, cy - a.at.y);
                let t = if length > 0.0 { (p.dot(step) / length).clamp(0.0, 1.0) } else { 0.0 };
                let half = a.press + (b.press - a.press) * t;
                let c = (half + 0.5 - (p - step * t).length()).clamp(0.0, (half * 2.0).min(1.0));
                *cover = (*cover).max((c * 255.0) as u8);
            }
        }
    }

    /// An arrowhead `size` long with its tip at `tip`.
    fn head(&mut self, tip: Pos2, along: Vec2, size: f32) {
        let (back, side) = (tip - along * size, along.rot90() * size * 0.42);
        self.convex(&[tip, back + side, back - side]);
    }

    /// The inside of a shape with no dents.
    fn convex(&mut self, outline: &[Pos2]) {
        const ROWS: usize = 8;
        let area = self.area;
        let (top, bottom) = outline.iter().fold((f32::MAX, f32::MIN), |(t, b), p| (t.min(p.y), b.max(p.y)));
        let mut sums = vec![0.0f32; area.width()];
        for y in Self::span(top, bottom, area.y0, area.y1) {
            sums.fill(0.0);
            for part in 0..ROWS {
                let cy = y as f32 + (part as f32 + 0.5) / ROWS as f32;
                let (mut left, mut right) = (f32::MAX, f32::MIN);
                for (i, a) in outline.iter().enumerate() {
                    let b = outline[(i + 1) % outline.len()];
                    if (a.y <= cy) != (b.y <= cy) {
                        let x = a.x + (b.x - a.x) * (cy - a.y) / (b.y - a.y);
                        (left, right) = (left.min(x), right.max(x));
                    }
                }
                if left < right {
                    let span = Self::span(left, right, area.x0, area.x1);
                    let row = &mut sums[span.start - area.x0..span.end - area.x0];
                    for (x, sum) in span.zip(row) {
                        let x = x as f32;
                        *sum += (right.min(x + 1.0) - left.max(x)).max(0.0);
                    }
                }
            }
            for (cover, sum) in self.row(y).iter_mut().zip(&sums) {
                *cover = (*cover).max((sum * 255.0 / ROWS as f32) as u8);
            }
        }
    }

    /// Text laid out with one pixel a point, from its top left corner.
    fn letters(&mut self, galley: &eframe::egui::Galley, at: Pos2, atlas: &ColorImage) {
        let area = self.area;
        let at = at.round();
        for row in &galley.rows {
            for glyph in row.glyphs.iter().filter(|g| !g.uv_rect.is_nothing()) {
                let uv = glyph.uv_rect;
                let corner = (at + row.pos.to_vec2() + glyph.pos.to_vec2() + uv.offset).round();
                for v in uv.min[1]..uv.max[1] {
                    let y = corner.y + f32::from(v - uv.min[1]);
                    if y < area.y0 as f32 || y >= area.y1 as f32 {
                        continue;
                    }
                    let line = self.row(y as usize);
                    for u in uv.min[0]..uv.max[0] {
                        let x = corner.x + f32::from(u - uv.min[0]);
                        if x >= area.x0 as f32 && x < area.x1 as f32 {
                            let cover = &mut line[x as usize - area.x0];
                            let pixel = atlas.pixels.get(usize::from(v) * atlas.size[0] + usize::from(u));
                            *cover = (*cover).max(pixel.map_or(0, |p| p.a()));
                        }
                    }
                }
            }
        }
    }
}

/// The curve through a stroke's points: it bends at each point and passes
/// halfway between them, as pens and drawing apps do.
pub fn smooth(dots: &[Dot]) -> Vec<Dot> {
    if dots.len() < 3 {
        return dots.to_vec();
    }
    let half = |a: Dot, b: Dot| Dot { at: a.at.lerp(b.at, 0.5), press: (a.press + b.press) / 2.0 };
    let mut out = Vec::with_capacity(dots.len() * 2);
    out.push(dots[0]);
    for w in dots.windows(3) {
        let from = if out.len() == 1 { w[0] } else { half(w[0], w[1]) };
        let to = half(w[1], w[2]);
        let length = from.at.distance(w[1].at) + w[1].at.distance(to.at);
        let n = (length / 4.0).clamp(1.0, 12.0) as usize;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let mix = |a: f32, b: f32, c: f32| (1.0 - t) * (1.0 - t) * a + 2.0 * (1.0 - t) * t * b + t * t * c;
            out.push(Dot {
                at: pos2(mix(from.at.x, w[1].at.x, to.at.x), mix(from.at.y, w[1].at.y, to.at.y)),
                press: mix(from.press, w[1].press, to.press),
            });
        }
    }
    out.extend(dots.last());
    out
}

/// The colour of a pattern's dots and lines on `paper`.
pub fn pattern_color(paper: Rgba) -> Rgba {
    match paper.0[3] {
        // Seen on light and dark pages alike.
        0..=127 => Rgba([128, 128, 128, 90]),
        _ if paper.is_light() => Rgba([0x30, 0x50, 0x80, 48]),
        _ => Rgba([255, 255, 255, 40]),
    }
}

/// The dots or lines of `pattern` on a canvas of `size` points: each a
/// circle or a thin line, by its two ends.
pub fn pattern_marks(pattern: Pattern, size: Vec2) -> impl Iterator<Item = (Pos2, Pos2)> {
    let along = |to: f32| (1..).map(|i| i as f32 * Pattern::STEP).take_while(move |v| *v < to);
    let rows = matches!(pattern, Pattern::Grid | Pattern::Lines);
    let columns = pattern == Pattern::Grid;
    let dots = pattern == Pattern::Dots;
    let rows = along(size.y).filter(move |_| rows).map(move |y| (pos2(0.0, y), pos2(size.x, y)));
    let columns = along(size.x).filter(move |_| columns).map(move |x| (pos2(x, 0.0), pos2(x, size.y)));
    let dots = along(size.y).filter(move |_| dots).flat_map(move |y| along(size.x).map(move |x| (pos2(x, y), pos2(x, y))));
    rows.chain(columns).chain(dots)
}

/// The picture of `drawing`: the part `shown` of its canvas, on its paper.
pub fn picture(drawing: &Drawing, layer: &Layer, shown: Rect) -> image::DynamicImage {
    let scale = layer.scale;
    let mut paper = Layer::new(drawing.size, scale);
    paper.pixels.fill(drawing.paper.color.color());
    let color = pattern_color(drawing.paper.color);
    for (a, b) in pattern_marks(drawing.paper.pattern, drawing.size) {
        let width = if a == b { 2.0 } else { 1.0 };
        let half = width / 2.0 * scale;
        let area = paper.area(Rect::from_two_pos(a, b).expand(width));
        let mut mask = Mask { cover: std::mem::take(&mut paper.mask), area, stop: None };
        mask.clear();
        let px = |p: Pos2| Dot { at: (p.to_vec2() * scale).to_pos2(), press: half };
        mask.stroke(px(a), px(b));
        paper.colour(&mask, color);
        paper.mask = mask.cover;
    }
    let edge = |v: f32, max: usize| ((v * scale).round() as usize).min(max);
    let part = Area { x0: edge(shown.min.x, layer.width), y0: edge(shown.min.y, layer.height), x1: edge(shown.max.x, layer.width), y1: edge(shown.max.y, layer.height) };
    let part = if part.is_empty() { layer.all() } else { part };
    let mut out = image::RgbaImage::new(part.width() as u32, part.height() as u32);
    let mut solid = true;
    for (y, row) in out.rows_mut().enumerate() {
        let from = (part.y0 + y) * layer.width + part.x0;
        for ((pixel, ink), paper) in row.zip(&layer.pixels[from..]).zip(&paper.pixels[from..]) {
            pixel.0 = paper.blend(*ink).to_srgba_unmultiplied();
            solid &= pixel.0[3] == 255;
        }
    }
    let out = image::DynamicImage::ImageRgba8(out);
    // Without see-through parts the file is smaller.
    if solid { out.to_rgb8().into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::super::{file::tests::sample, Form, Paper};
    use super::*;

    fn letters() -> Letters {
        Letters::new(crate::theme::builtin_fonts())
    }

    fn item(shape: Shape, width: f32) -> Item {
        Item { shape, color: Rgba([255, 0, 0, 255]), width, dash: Dash::Solid, fill: None }
    }

    fn drawn(item: Item, scale: f32) -> Layer {
        let mut layer = Layer::new(vec2(100.0, 100.0), scale);
        layer.draw(std::iter::once(&item), layer.all(), &mut letters(), None);
        layer
    }

    fn alpha(l: &Layer, x: usize, y: usize) -> u8 {
        l.pixels[y * l.width + x].a()
    }

    #[test]
    fn shapes_cover_the_pixels_they_should() {
        let line = drawn(item(Shape::Line { from: pos2(10.0, 50.0), to: pos2(90.0, 50.0), heads: [false; 2] }, 4.0), 1.0);
        assert_eq!([47, 48, 49, 50, 51, 52].map(|y| alpha(&line, 50, y)), [0, 255, 255, 255, 255, 0]);
        assert_eq!((alpha(&line, 5, 50), alpha(&line, 95, 50)), (0, 0));
        // Two pixels a point.
        assert_eq!(alpha(&drawn(item(Shape::Line { from: pos2(10.0, 50.0), to: pos2(90.0, 50.0), heads: [false; 2] }, 4.0), 2.0), 100, 103), 255);

        let mut ellipse = item(Shape::Form(Form::Ellipse, Rect::from_min_max(pos2(20.0, 20.0), pos2(80.0, 80.0))), 2.0);
        assert_eq!(alpha(&drawn(ellipse.clone(), 1.0), 50, 50), 0);
        ellipse.fill = Some(Rgba([0, 255, 0, 255]));
        let filled = drawn(ellipse, 1.0);
        assert_eq!((filled.pixels[50 * 100 + 50], alpha(&filled, 23, 23)), (Color32::GREEN, 0));

        let arrow = drawn(item(Shape::Line { from: pos2(10.0, 50.0), to: pos2(90.0, 50.0), heads: [false, true] }, 2.0), 1.0);
        assert!(alpha(&arrow, 81, 47) > 200, "the head is wider than the line");
        assert_eq!((alpha(&arrow, 93, 50), alpha(&arrow, 50, 47)), (0, 0));
    }

    #[test]
    fn a_see_through_stroke_that_crosses_itself_stays_even() {
        let dots = [(10.0, 10.0), (90.0, 90.0), (90.0, 10.0), (10.0, 90.0)].map(|(x, y)| Dot { at: pos2(x, y), press: 1.0 });
        let mut ink = item(Shape::Ink(dots.to_vec()), 10.0);
        ink.color.0[3] = 100;
        let layer = drawn(ink, 1.0);
        assert_eq!(layer.pixels.iter().map(|p| p.a()).max(), Some(100));
    }

    #[test]
    fn dashes_leave_gaps() {
        for dash in [Dash::Dashed, Dash::Dotted] {
            let line = drawn(Item { dash, ..item(Shape::Line { from: pos2(5.0, 50.0), to: pos2(95.0, 50.0), heads: [false; 2] }, 3.0) }, 1.0);
            let row: Vec<bool> = (5..95).map(|x| alpha(&line, x, 50) > 100).collect();
            let turns = row.windows(2).filter(|w| w[0] != w[1]).count();
            assert!(turns > 6, "{dash:?}: {turns}");
        }
    }

    #[test]
    fn drawing_a_part_again_gives_the_same_pixels() {
        let mut d = sample();
        let mut letters = letters();
        d.items.push(Arc::new(item(Shape::Text { at: pos2(150.0, 100.0), size: 30.0, text: "Ab\ncd".into(), extent: Vec2::ZERO }, 1.0)));
        letters.measure_all(&mut d);
        let mut whole = Layer::new(d.size, 1.5);
        whole.draw_all(&d, &mut letters, None);
        let text = whole.area(d.items[4].bounds());
        assert!(whole.image(text).pixels.iter().any(|p| p.a() > 200), "the text shows");
        let mut parts = Layer::new(d.size, 1.5);
        for x in 0..10 {
            for y in 0..10 {
                let r = Rect::from_min_size(pos2(x as f32 * 30.0, y as f32 * 20.0), vec2(30.0, 20.0));
                let area = parts.area(r);
                parts.draw(d.items.iter().map(|i| &**i), area, &mut letters, None);
            }
        }
        assert!(whole.pixels == parts.pixels);
    }

    #[test]
    fn a_picture_has_its_paper_and_only_the_part_drawn_on() {
        let mut d = sample();
        let mut layer = Layer::new(d.size, 2.0);
        layer.draw_all(&d, &mut letters(), None);
        let all = picture(&d, &layer, d.shown(false));
        assert_eq!((all.width(), all.height(), all.color().has_alpha()), (600, 400, false));
        let shown = d.shown(true);
        let part = picture(&d, &layer, shown);
        assert_eq!((part.width(), part.height()), ((shown.width() * 2.0) as u32, (shown.height() * 2.0) as u32));
        assert!(shown.width() < 300.0);
        d.paper = Paper { color: Rgba([0, 0, 0, 0]), pattern: Pattern::Blank };
        assert_eq!(picture(&d, &layer, d.shown(false)).to_rgba8().get_pixel(599, 399).0, [0; 4]);
    }

    #[test]
    fn nothing_is_drawn_outside_the_canvas() {
        // Far out, huge, empty or a single point: no panic, whatever it covers.
        let far = [pos2(-9000.0, -9000.0), pos2(9000.0, 9000.0), pos2(50.0, 50.0), pos2(50.0, 50.0)];
        for a in far {
            for b in far {
                for dash in Dash::ALL {
                    for form in Form::ALL {
                        drawn(Item { dash, fill: Some(Rgba::BLACK), ..item(Shape::Form(form, Rect::from_two_pos(a, b)), 60.0) }, 0.3);
                    }
                    drawn(Item { dash, ..item(Shape::Line { from: a, to: b, heads: [true; 2] }, 0.5) }, 1.0);
                    drawn(Item { dash, ..item(Shape::Ink(vec![Dot { at: a, press: 0.0 }, Dot { at: b, press: 1.0 }, Dot { at: a, press: 0.5 }]), 0.5) }, 1.0);
                }
            }
        }
        assert_eq!(scale_for(vec2(2400.0, 2400.0), 3.0, 100_000), (16_000_000.0f32 / 2400.0 / 2400.0).sqrt());
        assert_eq!(scale_for(vec2(800.0, 500.0), 2.0, 2048), 2.0);
    }
}

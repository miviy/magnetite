//! Draws equations: as part of a laid-out line of text, so they show, wrap and
//! scroll wherever text does, or as a picture for the printer.
//!
//! An equation in a line is one character, [`PLACE`], as wide as the equation.
//! Once the line is laid out, [`fill`] opens the room it needs above and below
//! and adds its letters to the line's own.
use std::sync::Arc;

use eframe::egui::{
    self,
    epaint::text::{FontsView, TextWrapping},
    epaint::{Mesh, Vertex},
    pos2,
    text::{LayoutJob, TextFormat},
    vec2, Align, Color32, FontId, Galley, Pos2, Rect, Vec2,
};

use crate::notes::images::wrap::Beside;
use super::{equation, layout, Equation, Shape};
use crate::theme;

/// Stands for an equation in a field's text. In the math font it is empty and
/// as wide as the font is large.
pub(crate) const PLACE: char = '\u{fffc}';
/// The first of the characters that do so in a page that is only read, one for
/// each equation, so that a copied text can have its source back. They are
/// private ones near the end of their plane: icon fonts use its start.
const NUMBERED: u32 = 0xFFA00;
const NUMBERS: usize = 1024;

/// The character for equation number `n` of a page.
pub(crate) fn numbered(n: usize) -> char {
    u32::try_from(n).ok().filter(|_| n < NUMBERS).and_then(|n| char::from_u32(NUMBERED + n)).unwrap_or(PLACE)
}

/// Which equation of a page `c` stands for.
pub(crate) fn number(c: char) -> Option<usize> {
    (c as u32).checked_sub(NUMBERED).map(|n| n as usize).filter(|n| *n < NUMBERS)
}

/// How an equation is drawn.
#[derive(Clone, Debug)]
pub(crate) struct Look {
    /// The text around it. Its letters have the same size.
    pub font: FontId,
    pub color: Color32,
    /// For the source of one that can't be read.
    pub broken: Color32,
    /// What it is drawn on: colours chosen in it are kept readable there.
    pub on: Color32,
}

/// An equation in a line of text.
#[derive(Clone, Debug)]
pub(crate) struct Placeholder {
    eq: Equation,
    size: f32,
    look: Look,
    color: Color32,
}

/// The math font's small letters are lower than those of most text fonts: this
/// much larger, they look as large.
const SCALE: f32 = 1.12;

/// How much smaller than the text a wide equation may get to fit its line.
const LEAST: f32 = 0.45;

impl Placeholder {
    /// `room`: how wide the line is. One that can't be read shows its source.
    pub(crate) fn new(fonts: &mut FontsView<'_>, source: &str, display: bool, look: Look, room: f32) -> Self {
        let size = look.font.size * SCALE;
        let mut width = |c: char| fonts.glyph_width(&look.font, c) / look.font.size;
        let (eq, color) = match equation(source, display, &mut width) {
            Ok(eq) if shows(&eq) => (eq, look.color),
            _ => (literal(source, &mut width), look.broken),
        };
        Self::fitted(eq, size, look, color, room)
    }

    fn fitted(eq: Equation, size: f32, look: Look, color: Color32, room: f32) -> Self {
        let fit = if eq.width > 0.0 { (room - 1.0) / (eq.width * size) } else { 1.0 };
        let size = if fit < 1.0 { size * fit.max(LEAST) } else { size };
        Self { eq, size, look, color }
    }

    pub(crate) fn size(&self) -> Vec2 {
        vec2(self.eq.width, self.eq.height + self.eq.depth) * self.size
    }

    /// The format of its [`PLACE`] in a line of text `like` this.
    pub(crate) fn format(&self, fonts: &mut FontsView<'_>, like: &TextFormat) -> TextFormat {
        let line = like.line_height.unwrap_or_else(|| fonts.row_height(&like.font_id));
        TextFormat { font_id: FontId::new((self.eq.width * self.size).max(1.0), theme::math_family()), line_height: Some(line), italics: false, color: Color32::TRANSPARENT, ..like.clone() }
    }
}

/// Whether there is something of it, if only the room of a `\phantom`.
fn shows(eq: &Equation) -> bool {
    !eq.parts.is_empty() || eq.width > 0.0
}

/// The most characters shown of the source of one that can't be read.
const MOST: usize = 80;

/// Whether `source` can't be read, and is too long to show whole as one
/// piece: a page shows it as ordinary text.
pub(crate) fn too_long_to_show(source: &str) -> bool {
    source.len() > MOST && super::problem(source).is_some()
}

/// The source as it is written, for an equation that can't be read.
fn literal(source: &str, width: &mut dyn FnMut(char) -> f32) -> Equation {
    let mut eq = Equation { height: 0.7, depth: 0.2, ..Equation::default() };
    let cut = source.chars().count() > MOST;
    for c in source.chars().take(MOST).chain(cut.then_some('…')).map(|c| if c.is_whitespace() || c.is_control() { ' ' } else { c }) {
        eq.parts.push(super::Part { x: eq.width, y: 0.0, shape: Shape::Char(c, 1.0), color: None });
        eq.width += if layout::has(c) { layout::advance(c) } else { width(c) };
    }
    eq
}

/// `job` laid out around the pictures `beside` it, with equations in the
/// places of these characters of its text.
pub(crate) fn lay_out(fonts: &mut FontsView<'_>, job: LayoutJob, equations: &[(usize, Placeholder)], beside: &Beside) -> Arc<Galley> {
    if equations.is_empty() {
        return beside.layout(job, |job| fonts.layout_job(job));
    }
    let all = job.text.chars().count();
    beside.layout(job, |part| {
        // Each part is the rest of the text.
        let before = all - part.text.chars().count();
        let first = equations.partition_point(|(at, _)| *at < before);
        let galley = fonts.layout_job(part);
        fill(fonts, galley, before, &equations[first..])
    })
}

/// The character positions of `galley` that hold these equations get them.
/// They count from `before` characters before its text.
fn fill(fonts: &mut FontsView<'_>, galley: Arc<Galley>, before: usize, equations: &[(usize, Placeholder)]) -> Arc<Galley> {
    if equations.is_empty() {
        return galley;
    }
    let ppp = galley.pixels_per_point;
    let up = |v: f32| (v * ppp).ceil() / ppp;
    let mut out = Galley::clone(&galley);
    let mut next = equations.iter().peekable();
    let (mut start, mut down) = (before, 0.0);
    out.mesh_bounds = Rect::NOTHING;
    out.rect = Rect::NOTHING;
    for placed in &mut out.rows {
        let end = start + placed.char_count_including_newline().0;
        let mut here = Vec::new();
        while let Some((at, eq)) = next.next_if(|(at, _)| *at < end) {
            here.extend(placed.glyphs.get(at - start).map(|g| (g.pos.x, eq)));
        }
        start = end;
        let (mut above, mut below) = (0.0f32, 0.0f32);
        if !here.is_empty() {
            // The line its letters stand on is that of the text beside it.
            let words = placed.glyphs.iter().find(|g| g.chr != PLACE && number(g.chr).is_none() && !g.chr.is_whitespace());
            let base = words.map_or_else(|| baseline(fonts, &here[0].1.look.font), |g| g.pos.y);
            let height = placed.size.y;
            for (_, eq) in &here {
                above = above.max(eq.eq.height * eq.size - base);
                below = below.max(base + eq.eq.depth * eq.size - height);
            }
            // Text has a little room of its own.
            let slack = 0.06 * height;
            above = if above > -slack { up(above + slack) } else { 0.0 };
            below = if below > -slack { up(below + slack) } else { 0.0 };
            let row = Arc::make_mut(&mut placed.row);
            for (x, eq) in here {
                draw(fonts, &mut row.visuals.mesh, eq, pos2(x, base), ppp);
            }
            row.visuals.mesh_bounds = row.visuals.mesh.calc_bounds();
        }
        down += above;
        placed.pos.y += down;
        down += below;
        out.rect |= placed.rect();
        out.mesh_bounds |= placed.visuals.mesh_bounds.translate(placed.pos.to_vec2());
    }
    out.rect.min.y = 0.0;
    out.rect.max.y = galley.rect.max.y + down;
    out.num_vertices = out.rows.iter().map(|r| r.visuals.mesh.vertices.len()).sum();
    out.num_indices = out.rows.iter().map(|r| r.visuals.mesh.indices.len()).sum();
    Arc::new(out)
}

/// An equation alone in a line, `room` wide at most.
pub(crate) fn line(fonts: &mut FontsView<'_>, source: &str, display: bool, look: Look, room: f32, place: char) -> Arc<Galley> {
    let eq = Placeholder::new(fonts, source, display, look, room);
    alone(fonts, eq, place)
}

/// An equation being written, in a galley of its own.
pub(crate) struct Edited {
    pub galley: Arc<Galley>,
    /// Where the left end of the line its letters stand on is in it.
    pub origin: Pos2,
    /// How large its letters are.
    pub size: f32,
    pub stops: Vec<super::edit::Stop>,
}

/// [`line`] for editing: with boxes left where nothing is written yet, and the
/// places for a caret. `None` when `source` can't be read.
pub(crate) fn edited(fonts: &mut FontsView<'_>, source: &str, display: bool, look: Look, room: f32) -> Option<Edited> {
    let mut width = |c: char| fonts.glyph_width(&look.font, c) / look.font.size;
    let (eq, stops) = super::edit::equation(source, display, &mut width).ok()?;
    let (size, color) = (look.font.size * SCALE, look.color);
    let base = baseline(fonts, &look.font);
    let eq = Placeholder::fitted(eq, size, look, color, room);
    let size = eq.size;
    let galley = alone(fonts, eq, PLACE);
    let origin = galley.rows.first().map_or(Pos2::ZERO, |r| r.pos + vec2(r.glyphs.first().map_or(0.0, |g| g.pos.x), base));
    Some(Edited { galley, origin, size, stops })
}

fn alone(fonts: &mut FontsView<'_>, eq: Placeholder, place: char) -> Arc<Galley> {
    let like = TextFormat { font_id: eq.look.font.clone(), color: eq.look.color, ..TextFormat::default() };
    let mut job = LayoutJob { wrap: TextWrapping::no_max_width(), ..LayoutJob::default() };
    job.append(place.encode_utf8(&mut [0; 4]), 0.0, eq.format(fonts, &like));
    let galley = fonts.layout_job(job);
    fill(fonts, galley, 0, &[(0, eq)])
}

/// How far below the top of a line of `font` its letters stand.
fn baseline(fonts: &mut FontsView<'_>, font: &FontId) -> f32 {
    let galley = fonts.layout_no_wrap("x".into(), font.clone(), Color32::WHITE);
    galley.rows.first().and_then(|r| r.glyphs.first()).map_or(font.size, |g| g.pos.y)
}

/// Add an equation whose left end stands at `at` to `mesh`, in the units a
/// line's own letters have there.
fn draw(fonts: &mut FontsView<'_>, mesh: &mut Mesh, eq: &Placeholder, at: Pos2, ppp: f32) {
    let round = |v: f32| (v * ppp).round() / ppp;
    for part in &eq.eq.parts {
        let color = part.color.map_or(eq.color, |[r, g, b]| crate::widgets::readable_on(Color32::from_rgb(r, g, b), eq.look.on));
        let p = at + vec2(part.x, -part.y) * eq.size;
        match part.shape {
            Shape::Char(c, scale) => {
                let family = if layout::has(c) { theme::math_family() } else { eq.look.font.family.clone() };
                // egui keeps letters at quarters of a pixel: whole pixels are
                // where it goes, the rest is part of its layout.
                let px = p.x * ppp;
                let quarter = ((px - px.floor()) * 4.0).round() / 4.0;
                let mut job = LayoutJob::default();
                let format = TextFormat { font_id: FontId::new(eq.size * scale, family), color, valign: Align::BOTTOM, ..TextFormat::default() };
                job.append(c.encode_utf8(&mut [0; 4]), quarter / ppp, format);
                let one = fonts.layout_job(job);
                let Some(row) = one.rows.first() else { continue };
                let Some(glyph) = row.glyphs.first() else { continue };
                let move_by = vec2(px.floor() / ppp, round(p.y - glyph.pos.y));
                add(mesh, &row.visuals.mesh, move_by);
            }
            Shape::Rule { w, h } => {
                let (w, h) = (w * eq.size, h * eq.size);
                let least = 1.0 / ppp;
                // As thick wherever it falls between pixels.
                let (rw, rh) = (if w < h { round(w).max(least) } else { w }, if h <= w { round(h).max(least) } else { h });
                let left = if w < h { round(p.x) } else { p.x };
                let bottom = if h <= w { round(p.y - h) + rh } else { p.y };
                mesh.add_colored_rect(Rect::from_min_max(pos2(left, bottom - rh), pos2(left + rw, bottom)), color);
            }
            Shape::Stop { .. } => {}
            Shape::Line { dx, dy, width } => {
                let to = vec2(dx, -dy) * eq.size;
                let side = to.normalized().rot90() * (width * eq.size / 2.0).max(0.5 / ppp);
                let soft = to.normalized().rot90() / ppp;
                let first = mesh.vertices.len() as u32;
                for (off, color) in [(side + soft, Color32::TRANSPARENT), (side, color), (-side, color), (-side - soft, Color32::TRANSPARENT)] {
                    mesh.colored_vertex(p + off, color);
                    mesh.colored_vertex(p + to + off, color);
                }
                for i in [0, 2, 4] {
                    mesh.add_triangle(first + i, first + i + 1, first + i + 2);
                    mesh.add_triangle(first + i + 1, first + i + 2, first + i + 3);
                }
            }
        }
    }
}

fn add(mesh: &mut Mesh, other: &Mesh, by: Vec2) {
    let first = mesh.vertices.len() as u32;
    mesh.vertices.extend(other.vertices.iter().map(|v| Vertex { pos: v.pos + by, ..*v }));
    mesh.indices.extend(other.indices.iter().map(|i| i + first));
}

/// An equation as a picture in black.
pub(crate) struct Picture {
    pub png: Vec<u8>,
    /// Its size on the page, and how much of it is below the line of text.
    pub size: Vec2,
    pub depth: f32,
    /// Room at each end for letters that reach past their own width.
    pub pad: f32,
    /// How many pixels were drawn.
    pub pixels: usize,
}

/// Makes the pictures of a printed page's equations.
pub(crate) struct Printer {
    fonts: egui::epaint::text::Fonts,
}

/// Pixels to a point of the page.
const FINE: f32 = 5.0;

impl Printer {
    pub(crate) fn new() -> Self {
        let options = egui::epaint::text::TextOptions { max_texture_side: 4096, ..Default::default() };
        Self { fonts: egui::epaint::text::Fonts::new(options, theme::builtin_fonts()) }
    }

    /// `None` when it can't be read: its source is printed instead.
    pub(crate) fn picture(&mut self, source: &str, display: bool, size: f32, room: f32) -> Option<Picture> {
        let options = *self.fonts.options();
        self.fonts.begin_pass(options);
        let mut fonts = self.fonts.with_pixels_per_point(FINE);
        let look = Look { font: theme::note(size), color: Color32::BLACK, broken: Color32::BLACK, on: Color32::WHITE };
        equation(source, display, &mut |_| 0.6).ok().filter(shows)?;
        let eq = Placeholder::new(&mut fonts, source, display, look, room);
        // Letters may reach a little past their own width. AppKit cuts a
        // picture off at whole points, so it has only those.
        let least = 1.0 + size * 0.12;
        let width = (eq.size().x + 2.0 * least).ceil();
        let pad = (width - eq.size().x) / 2.0;
        let base = ((eq.eq.height * eq.size + least) * FINE).ceil() / FINE;
        let height = (base + eq.eq.depth * eq.size + least).ceil();
        let (w, h) = ((width * FINE) as usize, (height * FINE) as usize);
        let mut mesh = Mesh::default();
        draw(&mut fonts, &mut mesh, &eq, pos2(pad, base), FINE);
        if w * h > 16_000_000 {
            return None;
        }
        let alpha = fill_pixels(&mesh, &fonts.image(), w, h);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for (color, a) in alpha {
            rgba.extend_from_slice(&[color[0], color[1], color[2], a]);
        }
        let image = image::RgbaImage::from_raw(w as u32, h as u32, rgba)?;
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).ok()?;
        let mut png = png.into_inner();
        write_density(&mut png);
        Some(Picture { png, size: vec2(w as f32, h as f32) / FINE, depth: h as f32 / FINE - base, pad, pixels: w * h })
    }
}

/// Write into a PNG that [`FINE`] of its pixels are a point of the page. AppKit
/// goes by that where it doesn't take the size the page gives a picture.
fn write_density(png: &mut Vec<u8>) {
    /// After the signature and the header, which has a fixed length.
    const AT: usize = 33;
    if png.len() < AT {
        return;
    }
    let per_metre = (f64::from(FINE) * 72.0 / 0.0254).round() as u32;
    let mut chunk = b"pHYs".to_vec();
    chunk.extend(per_metre.to_be_bytes());
    chunk.extend(per_metre.to_be_bytes());
    // The unit: metres.
    chunk.push(1);
    let mut crc = u32::MAX;
    for byte in &chunk {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    let length = (chunk.len() as u32 - 4).to_be_bytes();
    chunk.extend((!crc).to_be_bytes());
    png.splice(AT..AT, length.into_iter().chain(chunk));
}

/// The pixels that `mesh` covers, by their middles.
fn fill_pixels(mesh: &Mesh, atlas: &egui::ColorImage, w: usize, h: usize) -> Vec<([u8; 3], u8)> {
    let mut out = vec![([0u8; 3], 0u8); w * h];
    for t in mesh.indices.chunks_exact(3) {
        let v = [0, 1, 2].map(|i| mesh.vertices[t[i] as usize]);
        let p = v.map(|v| v.pos.to_vec2() * FINE);
        let cross = |a: Vec2, b: Vec2| a.x * b.y - a.y * b.x;
        let area = cross(p[1] - p[0], p[2] - p[0]);
        if area.abs() < 1e-6 {
            continue;
        }
        let span = |a: f32, b: f32, c: f32, most: usize| {
            let (lo, hi) = (a.min(b).min(c).floor().max(0.0), a.max(b).max(c).ceil().max(0.0));
            (lo as usize).min(most)..(hi as usize).min(most)
        };
        for y in span(p[0].y, p[1].y, p[2].y, h) {
            for x in span(p[0].x, p[1].x, p[2].x, w) {
                let q = vec2(x as f32 + 0.5, y as f32 + 0.5);
                let a = cross(p[1] - q, p[2] - q) / area;
                let b = cross(p[2] - q, p[0] - q) / area;
                let c = 1.0 - a - b;
                if a < 0.0 || b < 0.0 || c < 0.0 {
                    continue;
                }
                let uv = v[0].uv.to_vec2() * a + v[1].uv.to_vec2() * b + v[2].uv.to_vec2() * c;
                let texel = atlas.pixels.get(uv.y as usize * atlas.size[0] + uv.x as usize).map_or(0, Color32::a);
                let inked = f32::from(v[0].color.a()) * a + f32::from(v[1].color.a()) * b + f32::from(v[2].color.a()) * c;
                let alpha = (f32::from(texel) * inked / 255.0).round() as u8;
                let solid = v.iter().map(|v| v.color).max_by_key(Color32::a).unwrap_or(Color32::BLACK);
                let pixel = &mut out[y * w + x];
                if alpha > pixel.1 {
                    *pixel = ([solid.r(), solid.g(), solid.b()], alpha);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::images::{links::Side, wrap::Floats};

    /// Text beside a picture is laid out in parts, each with its equations.
    #[test]
    fn equations_go_around_pictures() {
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::builtin_fonts());
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.fonts_mut(|fonts| {
                let mut floats = Floats::new(400.0, 14.0);
                floats.put(Side::Left, 0.0, vec2(150.0, 60.0));
                let beside = floats.beside(0.0);
                let like = TextFormat { font_id: theme::note(14.0), color: Color32::BLACK, ..TextFormat::default() };
                let look = Look { font: like.font_id.clone(), color: like.color, broken: like.color, on: Color32::WHITE };
                let mut job = LayoutJob { wrap: TextWrapping::wrap_at_width(400.0), ..LayoutJob::default() };
                let mut drawn = Vec::new();
                for i in 0..20 {
                    job.append("some words é ", 0.0, like.clone());
                    // A wide one gets smaller, to fit beside the picture.
                    let tex = if i == 0 { "a+b+c+d+e+f+g+h+i+j+k+l+m+n" } else { r"\frac{1}{x}" };
                    let eq = Placeholder::new(fonts, tex, false, look.clone(), beside.narrowest(400.0));
                    drawn.push((job.text.chars().count(), eq.clone()));
                    job.append(&PLACE.to_string(), 0.0, eq.format(fonts, &like));
                }
                let galley = lay_out(fonts, job, &drawn, &beside);
                assert!(galley.rows.first().unwrap().pos.x > 150.0 && galley.rows.last().unwrap().pos.x == 0.0);
                let mut bottom = 0.0;
                let mut found = 0;
                for row in &galley.rows {
                    assert!(row.pos.y >= bottom - 0.1 && row.rect().right() <= 401.0);
                    bottom = row.rect().bottom();
                    for g in row.glyphs.iter().filter(|g| g.chr == PLACE) {
                        found += 1;
                        // Its letters are where its place is.
                        let inside = |v: &&Vertex| v.pos.x >= g.pos.x - 1.0 && v.pos.x <= g.max_x() + 1.0;
                        assert!(row.visuals.mesh.vertices.iter().filter(inside).count() >= 12);
                    }
                }
                assert_eq!(found, 20);
            });
        });
    }
}

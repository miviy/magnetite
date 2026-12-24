//! The text cursor (caret): its shape, colour, size and blinking
//! (Settings > Appearance > Typing cursor).
//!
//! egui draws a line and nothing else, so colour, thickness and blinking go
//! into its style ([`style`]) and reach every field, while the note editors
//! draw their own caret in place of egui's ([`field`]), which can have any
//! [`Shape`] and keeps the letters it covers readable.
//!
//! Blinking wakes the window twice a cycle, so [`tick`] ends it once nothing
//! was typed or clicked for [`BLINK_FOR`]: the caret then stays on, and an
//! idle window stays idle. Without blinking nothing here asks for a repaint.

use std::{ops::RangeInclusive, sync::Arc};

use eframe::egui::{
    self,
    emath::GuiRounding,
    epaint::{
        text::{Glyph, RowVisuals},
        Mesh,
    },
    style::TextCursorStyle,
    text::{CCursor, CharIndex, Galley},
    text_edit::TextEditOutput,
    Color32, Event, FontId, Pos2, Rect, Stroke,
};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::{theme, widgets};

/// How long the caret goes on blinking after the last key or click, in seconds.
const BLINK_FOR: f64 = 10.0;
/// What Settings offers: points, percent of the letters' height, and seconds
/// from one blink to the next.
pub const THICKNESS: RangeInclusive<f32> = 1.0..=8.0;
pub const HEIGHT: RangeInclusive<u8> = 40..=140;
pub const PERIOD: RangeInclusive<f32> = 0.3..=3.0;
/// The least contrast (APCA) the caret has with what it is on. Text needs more to
/// be read, but a caret only has to be found.
const VISIBLE: f32 = 20.0;

/// A line up to this wide stands between two letters without hiding either.
const THIN: f32 = 3.0;

/// What the caret looks like in notes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    /// Between two letters.
    #[default]
    Line,
    /// Over a letter, as in a terminal.
    Block,
    /// Under a letter.
    Underline,
}

impl Shape {
    pub const ALL: [Shape; 3] = [Shape::Line, Shape::Block, Shape::Underline];

    /// Saved in `settings.json`; never renamed.
    pub fn id(self) -> &'static str {
        match self {
            Shape::Line => "line",
            Shape::Block => "block",
            Shape::Underline => "underline",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Shape::Line => "Line",
            Shape::Block => "Block",
            Shape::Underline => "Underline",
        }
    }

    /// The shape saved as `id`; anything else means a line.
    pub fn from_id(id: &str) -> Shape {
        Shape::ALL.into_iter().find(|s| s.id() == id).unwrap_or_default()
    }

    /// Whether [`CaretSettings::height`] shows on it.
    pub fn has_height(self) -> bool {
        self != Shape::Underline
    }
}

/// Where the caret's colour comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tint {
    #[default]
    Accent,
    Text,
    /// [`CaretSettings::custom`].
    Custom,
}

impl Tint {
    pub const ALL: [Tint; 3] = [Tint::Accent, Tint::Text, Tint::Custom];

    /// Saved in `settings.json`; never renamed.
    pub fn id(self) -> &'static str {
        match self {
            Tint::Accent => "accent",
            Tint::Text => "text",
            Tint::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tint::Accent => "Accent colour",
            Tint::Text => "Text colour",
            Tint::Custom => "Custom",
        }
    }

    /// The choice saved as `id`; anything else means the accent.
    pub fn from_id(id: &str) -> Tint {
        Tint::ALL.into_iter().find(|t| t.id() == id).unwrap_or_default()
    }
}

/// Settings > Appearance > Typing cursor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaretSettings {
    /// A [`Shape`] id.
    pub shape: String,
    /// A [`Tint`] id.
    pub color: String,
    /// The colour for [`Tint::Custom`], as `#rrggbb`.
    pub custom: String,
    /// Of a line or underline, in points.
    pub thickness: f32,
    /// Of a line or block, in percent of the letters' height.
    pub height: u8,
    pub blink: bool,
    /// Seconds from one blink to the next.
    pub period: f32,
}

impl Default for CaretSettings {
    fn default() -> Self {
        Self {
            shape: Shape::default().id().to_owned(),
            color: Tint::default().id().to_owned(),
            custom: "#ff9f0a".to_owned(),
            thickness: 2.0,
            height: 100,
            blink: true,
            period: 1.0,
        }
    }
}

/// `value` within `range`, or `default` when it isn't a number.
fn within(value: f32, range: &RangeInclusive<f32>, default: f32) -> f32 {
    if value.is_finite() { value.clamp(*range.start(), *range.end()) } else { default }
}

impl CaretSettings {
    pub fn shape(&self) -> Shape {
        Shape::from_id(&self.shape)
    }

    pub fn tint(&self) -> Tint {
        Tint::from_id(&self.color)
    }

    /// The colour in a theme with colours `c`. One that would all but vanish
    /// into the page or a text field gives way to the text's.
    fn color(&self, c: &theme::Colors) -> Color32 {
        let wanted = match self.tint() {
            Tint::Accent => c.accent,
            Tint::Text => c.text,
            Tint::Custom => theme::parse_hex(&self.custom).unwrap_or(c.accent),
        };
        let shows = |on| widgets::text_contrast(wanted, on).abs() >= VISIBLE;
        if shows(c.base) && shows(c.field) { wanted } else { c.text }
    }
}

/// egui's caret in a theme with colours `c`, for every field.
pub fn style(s: &CaretSettings, c: &theme::Colors) -> TextCursorStyle {
    let half = within(s.period, &PERIOD, 1.0) / 2.0;
    TextCursorStyle {
        stroke: Stroke::new(within(s.thickness, &THICKNESS, 2.0), s.color(c)),
        blink: s.blink,
        on_duration: half,
        off_duration: half,
        ..TextCursorStyle::default()
    }
}

/// Where the time of the last key or click is kept (temp memory).
fn active_id() -> egui::Id {
    egui::Id::new("caret.active")
}

/// Whether the caret shows at once and starts its cycle again after `event`.
fn wakes(event: &Event) -> bool {
    matches!(
        event,
        Event::Key { pressed: true, .. }
            | Event::Text(_)
            | Event::Paste(_)
            | Event::Cut
            | Event::Ime(_)
            | Event::PointerButton { pressed: true, .. }
            | Event::WindowFocused(true)
    )
}

/// Once a frame, before anything is drawn: note when something was last
/// typed or clicked, and stop the blinking a while after that. `blink`:
/// Settings asks for it.
pub fn tick(ctx: &egui::Context, blink: bool) {
    let (now, awake) = ctx.input(|i| (i.time, i.events.iter().any(wakes)));
    let since = ctx.data_mut(|d| {
        let since = d.get_temp_mut_or(active_id(), now);
        if awake {
            *since = now;
        }
        *since
    });
    let blink = blink && now - since < BLINK_FOR;
    let themes = [egui::Theme::Dark, egui::Theme::Light];
    if themes.iter().all(|t| ctx.style_of(*t).visuals.text_cursor.blink == blink) {
        return;
    }
    for theme in themes {
        ctx.style_mut_of(theme, |style| style.visuals.text_cursor.blink = blink);
    }
    // This frame's `Ui` has the style from before: the next one draws a caret
    // that starts to blink, and sets the timer that blinking needs.
    ctx.request_repaint();
}

/// What a mode of the editor makes of the caret (a block to move with, say).
/// Its colour, size and blinking stay as chosen in Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub shape: Shape,
    /// The character to stand on, counted as the text field that holds the
    /// caret counts them, or `None` for where its own caret is. With text
    /// selected that is after the last letter rather than on it.
    pub at: Option<usize>,
}

/// The caret as a note editor draws it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    shape: Shape,
    /// Percent of the letters' height.
    height: f32,
    /// See [`Mode::at`].
    at: Option<usize>,
}

impl Look {
    /// As chosen in Settings, or as the editor's `mode` has it.
    pub fn of(s: &CaretSettings, mode: Option<Mode>) -> Look {
        let mode = mode.unwrap_or(Mode { shape: s.shape(), at: None });
        Look { shape: mode.shape, height: f32::from(s.height.clamp(*HEIGHT.start(), *HEIGHT.end())), at: mode.at }
    }
}

/// `show` a note's text field with the caret drawn as `look` in place of
/// egui's. `None` leaves it to egui, whose line follows what an input method
/// is composing. `font`: of the field's ordinary text.
pub fn field(ui: &mut egui::Ui, look: Option<Look>, font: &FontId, show: impl FnOnce(&mut egui::Ui) -> TextEditOutput) -> TextEditOutput {
    let Some(look) = look else { return show(ui) };
    let hidden = TextCursorStyle { stroke: Stroke::NONE, blink: false, ..TextCursorStyle::default() };
    let style = std::mem::replace(&mut ui.visuals_mut().text_cursor, hidden);
    let out = show(ui);
    ui.visuals_mut().text_cursor = style;
    if out.response.response.has_focus() {
        // As egui reads it: also in the frame a click gives the field focus.
        if let Some(range) = out.state.cursor.range(&out.galley) {
            // On a letter, not after the one before it where a line wraps.
            let at = look.at.map(|at| CCursor { index: CharIndex(at), prefer_next_row: true });
            paint(ui, look, &out.galley, out.galley_pos, at.unwrap_or(range.primary), font);
        }
    }
    out
}

/// Draw the caret at `cursor` in `galley`, which is drawn at `pos`. `font`:
/// of its ordinary text, for how wide a letter is where there is none. Like
/// egui's, it shows only in a window that has the keyboard.
pub fn paint(ui: &egui::Ui, look: Look, galley: &Galley, pos: Pos2, cursor: CCursor, font: &FontId) {
    let (focused, now) = ui.input(|i| (i.focused, i.time));
    if !focused {
        return;
    }
    let style = &ui.visuals().text_cursor;
    if style.blink {
        let since = ui.data(|d| d.get_temp::<f64>(active_id())).unwrap_or(now);
        let (on, off) = (f64::from(style.on_duration), f64::from(style.off_duration));
        let at = (now - since).max(0.0) % (on + off);
        let shown = at < on;
        // egui wakes a frame before the time it is given. That is too soon to
        // change anything, and it would take another frame or two to get there.
        let early = f64::from(ui.input(|i| i.predicted_dt)) + 0.002;
        let next = if shown { on - at } else { on + off - at } + early;
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(next));
        if !shown {
            return;
        }
    }
    let painter = ui.painter();
    let color = style.stroke.color;
    let letter = painter.layout_no_wrap("n".to_owned(), font.clone(), color);
    let Some((row, rect)) = place(look, style.stroke.width, galley, cursor, &letter) else { return };
    let rect = rect.translate(pos.to_vec2()).round_to_pixels(ui.pixels_per_point());
    if !painter.clip_rect().intersects(rect) {
        return;
    }
    painter.rect_filled(rect, 0.0, color);
    if look.shape == Shape::Line && rect.width() <= THIN {
        return;
    }
    // The letters it covers again, in a colour that reads on it.
    let covered = rect.translate(-(pos.to_vec2() + galley.rows[row].pos.to_vec2()));
    if let Some(letters) = letters(galley, row, covered, &letter, widgets::contrast_text(color)) {
        painter.with_clip_rect(rect.intersect(painter.clip_rect())).galley(pos, letters, color);
    }
}

/// The row of `galley` the caret is on, and the caret relative to the galley.
/// `letter`: an ordinary letter laid out on its own.
fn place(look: Look, thickness: f32, galley: &Galley, cursor: CCursor, letter: &Galley) -> Option<(usize, Rect)> {
    let end = galley.end();
    let cursor = if cursor.index.0 > end.index.0 { end } else { cursor };
    let at = galley.layout_from_cursor(cursor);
    let row = galley.rows.get(at.row)?;
    let column = at.column.0.min(row.glyphs.len());
    let x = row.pos.x + row.x_offset(CharIndex(column));
    // The letter the caret is on, or else the one before it.
    let on = row.glyphs[column..].first().filter(|g| !g.chr.is_control() || g.chr == '\t');
    let near = on.or_else(|| row.glyphs[..column].last());
    let (top, bottom) = match near {
        Some(g) => (row.pos.y + g.pos.y - g.font_ascent, row.pos.y + g.pos.y - g.font_ascent + g.font_height),
        None => (row.min_y(), row.max_y()),
    };
    let ordinary = letter.rows.first().and_then(|r| r.glyphs.first());
    let (letter_w, letter_h) = ordinary.map_or((8.0, 16.0), |g| (g.advance_width, g.font_height));
    // Beside larger text (a heading) the letter to come is larger too.
    let wide = letter_w * near.map_or(1.0, |g| if letter_h > 0.0 { g.font_height / letter_h } else { 1.0 });
    let width = match on {
        Some(g) if g.chr == '\t' => g.advance_width.min(wide),
        Some(_) => character(galley, cursor.index, &row.glyphs[column..]).iter().map(|g| g.advance_width).sum(),
        None => wide,
    };
    // Nothing to stand on: part of a letter drawn with the one before it.
    let width = if width > 0.5 { width } else { wide };
    let scaled = |top: f32, bottom: f32| {
        let trim = (bottom - top) * (1.0 - look.height / 100.0) / 2.0;
        (top + trim, bottom - trim)
    };
    let rect = match look.shape {
        Shape::Line => {
            // As tall as egui's own, which is slightly taller than the row.
            // A thick one grows to the right, as its letters are drawn on it.
            let (top, bottom) = scaled(row.min_y() - 1.5, row.max_y() + 1.5);
            let left = x - thickness.min(THIN) / 2.0;
            Rect::from_min_max(egui::pos2(left, top), egui::pos2(left + thickness, bottom))
        }
        Shape::Block => {
            let (top, bottom) = scaled(top, bottom);
            Rect::from_min_max(egui::pos2(x, top), egui::pos2(x + width, bottom))
        }
        Shape::Underline => Rect::from_min_max(egui::pos2(x, bottom - thickness), egui::pos2(x + width, bottom)),
    };
    Some((at.row, rect))
}

/// The first of `glyphs`, those of `galley` from its character `at`, and those
/// that belong to the same character as the reader sees it: an accent, or the
/// parts of an emoji.
fn character<'a>(galley: &Galley, at: CharIndex, glyphs: &'a [Glyph]) -> &'a [Glyph] {
    let Some(second) = glyphs.get(1) else { return glyphs };
    if second.chr.is_ascii() {
        return &glyphs[..1];
    }
    // From the text: a glyph drawn with the one before it doesn't tell which
    // character it stands for. Emoji have up to about a dozen parts; the limit
    // is for a line of nothing but accents.
    let text: String = galley.text().chars().skip(at.0).take(64).collect();
    let n = text.graphemes(true).next().map_or(1, |g| g.chars().count());
    &glyphs[..n.min(glyphs.len())]
}

/// The letters of row `row` that `covered` (relative to the row) touches, in
/// `color` and nothing else of the row: no highlight, selection or underline.
/// They are the very shapes already drawn, so they line up to the pixel.
/// `base`: a galley of one row to put them in.
fn letters(galley: &Galley, row: usize, covered: Rect, base: &Galley, color: Color32) -> Option<Arc<Galley>> {
    let from = &galley.rows[row];
    let visuals = &from.visuals;
    let drawn = &visuals.mesh;
    let mut mesh = Mesh::with_texture(drawn.texture_id);
    // Not the edge of a letter beside it.
    let covered = covered.shrink2(egui::vec2(1.0, 0.0));
    for corners in drawn.indices.get(visuals.glyph_index_start..)?.chunks_exact(3) {
        if !corners.iter().all(|&v| visuals.glyph_vertex_range.contains(&(v as usize))) {
            continue;
        }
        let points = corners.iter().map(|&v| drawn.vertices[v as usize]);
        let mut bounds = Rect::NOTHING;
        points.clone().for_each(|v| bounds.extend_with(v.pos));
        if !bounds.intersects(covered) {
            continue;
        }
        for v in points {
            mesh.indices.push(mesh.vertices.len() as u32);
            mesh.vertices.push(egui::epaint::Vertex { color, ..v });
        }
    }
    if mesh.is_empty() {
        return None;
    }
    let mut out = base.clone();
    out.rows.truncate(1);
    let placed = out.rows.first_mut()?;
    placed.pos = from.pos;
    let bounds = mesh.calc_bounds();
    (out.num_vertices, out.num_indices) = (mesh.vertices.len(), mesh.indices.len());
    out.mesh_bounds = bounds.translate(from.pos.to_vec2());
    out.rect = out.mesh_bounds;
    let glyph_vertex_range = 0..mesh.vertices.len();
    Arc::make_mut(&mut placed.row).visuals = RowVisuals { mesh, mesh_bounds: bounds, glyph_index_start: 0, glyph_vertex_range };
    Some(Arc::new(out))
}

#[cfg(test)]
pub(crate) mod tests;

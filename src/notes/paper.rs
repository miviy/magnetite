//! Notebook paper: faint rules under the lines of a note, like a ruled page.
//!
//! The rules are painted behind the text from where it was laid out, so they
//! follow it through scrolling, zooming and font size changes. They are only a
//! way of showing the note: nothing is added to the Markdown or its layout.
use eframe::egui::{
    self,
    emath::{GuiRounding, Rangef},
    layers::ShapeIdx,
    text::Galley,
    Color32, Pos2, Shape, Stroke,
};

/// Reserve the place the rules are painted in. Anything added to `ui` after
/// this is drawn over them.
pub(crate) fn reserve(ui: &egui::Ui) -> ShapeIdx {
    ui.painter().add(Shape::Noop)
}

/// Rules across `page` under each row of `galley`, laid out at `pos`, then
/// every `pitch` on down the view.
pub(crate) fn under_text(ui: &egui::Ui, slot: ShapeIdx, page: Rangef, pos: Pos2, galley: &Galley, pitch: f32) {
    let top = ui.clip_rect().top();
    // Rows are in order: start at the first one in view, even in a long note.
    let first = galley.rows.partition_point(|row| pos.y + row.max_y() < top);
    let bottoms = galley.rows[first..].iter().map(|row| pos.y + row.max_y());
    let last = galley.rows.last().map_or(pos.y, |row| pos.y + row.max_y());
    paint(ui, slot, page, bottoms, last, pitch);
}

/// Rules across `page` for a page laid out widget by widget. Only the ones
/// in view are kept.
pub(crate) struct Lines {
    page: Rangef,
    view: Rangef,
    ys: Vec<f32>,
}

impl Lines {
    pub(crate) fn new(ui: &egui::Ui, page: Rangef) -> Self {
        Self { page, view: ui.clip_rect().y_range(), ys: Vec::new() }
    }

    /// A rule at `y`: the bottom of a line or of a block of lines.
    pub(crate) fn add(&mut self, y: f32) {
        if self.view.contains(y) {
            self.ys.push(y);
        }
    }

    /// Rules between the rows of a paragraph laid out at `top`. The rule
    /// under its last row is the bottom of the block that holds it, which
    /// may be taller (a checkbox beside a small font).
    pub(crate) fn wraps(&mut self, top: f32, galley: &Galley) {
        for row in galley.rows.iter().rev().skip(1) {
            self.add(top + row.max_y());
        }
    }

    /// Paint the rules into `slot`, then every `pitch` below `last`.
    pub(crate) fn paint(mut self, ui: &egui::Ui, slot: ShapeIdx, last: f32, pitch: f32) {
        self.ys.sort_by(f32::total_cmp);
        // The cells of a table row, and a block ending with its last row,
        // share a line.
        self.ys.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        paint(ui, slot, self.page, self.ys, last, pitch);
    }
}

/// The colour of a rule: a little off the page, with the cool tint of the
/// lines on real paper.
pub(crate) fn rule_color(visuals: &egui::Visuals) -> Color32 {
    if visuals.dark_mode {
        Color32::from_rgb(47, 51, 60)
    } else {
        Color32::from_rgb(214, 223, 237)
    }
}

/// A line across `x` at `y`, a whole number of pixels thick and on the pixel
/// grid, so it stays sharp at any zoom.
pub(crate) fn sharp_hline(ui: &egui::Ui, x: Rangef, y: f32, color: Color32) -> Shape {
    let ppp = ui.ctx().pixels_per_point();
    let px = ppp.round().max(1.0);
    let y = if px % 2.0 == 1.0 { y.round_to_pixel_center(ppp) } else { y.round_to_pixels(ppp) };
    Shape::hline(x, y, Stroke::new(px / ppp, color))
}

/// `page` is the width of the page: a vertical scroll area only clips
/// vertically, so the view can reach past it into panels beside it.
fn paint(ui: &egui::Ui, slot: ShapeIdx, page: Rangef, lines: impl IntoIterator<Item = f32>, last: f32, pitch: f32) {
    let color = rule_color(ui.visuals());
    let rules = positions(lines, last, pitch, ui.clip_rect().y_range())
        .map(|y| sharp_hline(ui, page, y, color))
        .collect();
    ui.painter().set(slot, Shape::Vec(rules));
}

/// Where rules go within `view`: at each of `lines` (in order), then every
/// `pitch` after `last`, the bottom of the text.
fn positions(lines: impl IntoIterator<Item = f32>, last: f32, pitch: f32, view: Rangef) -> impl Iterator<Item = f32> {
    let text = lines.into_iter().skip_while(move |y| *y < view.min).take_while(move |y| *y <= view.max);
    // The first blank line at or below the top of the view. A view without
    // bounds or a pitch under a point (only from bad input) gets no blank
    // lines rather than an endless run of them.
    let start = (pitch >= 1.0 && view.span().is_finite())
        .then(|| last + ((view.min - last) / pitch).ceil().max(1.0) * pitch);
    let blank = std::iter::successors(start, move |y| Some(y + pitch)).take_while(move |y| *y <= view.max);
    text.chain(blank)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(lines: &[f32], last: f32, pitch: f32, view: (f32, f32)) -> Vec<f32> {
        positions(lines.iter().copied(), last, pitch, Rangef::new(view.0, view.1)).collect()
    }

    #[test]
    fn rules_follow_the_lines_then_the_pitch_below_them() {
        // A heading row is taller than the body rows around it.
        let lines = [20.0, 56.0, 76.0];
        assert_eq!(at(&lines, 76.0, 20.0, (0.0, 140.0)), [20.0, 56.0, 76.0, 96.0, 116.0, 136.0]);
    }

    #[test]
    fn only_rules_in_view_are_made() {
        let lines = [20.0, 40.0, 60.0, 80.0];
        assert_eq!(at(&lines, 80.0, 20.0, (30.0, 70.0)), [40.0, 60.0]);
        // Scrolled below the text, the blank lines keep their spacing.
        assert_eq!(at(&lines, 80.0, 20.0, (130.0, 170.0)), [140.0, 160.0]);
    }

    #[test]
    fn bad_pitch_or_view_never_runs_away() {
        for pitch in [0.0, -3.0, f32::NAN] {
            assert_eq!(at(&[10.0], 10.0, pitch, (0.0, 1e6)), [10.0]);
        }
        assert_eq!(at(&[10.0], 10.0, 20.0, (0.0, f32::INFINITY)), [10.0]);
        assert!(at(&[], f32::NAN, 20.0, (0.0, 100.0)).is_empty());
    }
}

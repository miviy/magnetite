//! The page a note is shown on: how wide it is, the margins between its
//! edges and the text, and its zoom.
//!
//! The page is as wide as the text column (Settings > Notes) with normal
//! margins around it, centred in the pane, and never wider than the pane.
//! The margins lie inside it, so changing one always moves the text's edge.
//! Zoom scales the whole page: its text, pictures, width and margins.
//! Paper has a fixed size, so printing has margins of its own.

use eframe::egui;
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

use super::markdown::LARGEST;
use crate::fonts::MAX_GLYPH_EM;
use crate::model::NoteLook;

/// Zoom of a note's page (1.0 = 100%).
pub const ZOOM: RangeInclusive<f32> = 0.5..=3.0;
/// A margin of a note's page, in points at 100%.
pub const MARGIN: RangeInclusive<f32> = 0.0..=300.0;
/// A margin of a printed page, in points on paper (72 are an inch).
pub const PAPER_MARGIN: RangeInclusive<f32> = 0.0..=180.0;

/// In a pane narrower than this the side margins shrink with it.
const NARROW: f32 = 640.0;
/// The most of the page the side margins take together.
const MOST_MARGIN: f32 = 0.5;

/// The margins of a note on screen, in points at 100%.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Margins {
    pub left: f32,
    pub right: f32,
    pub top: f32,
}

impl Default for Margins {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl Margins {
    pub const NARROW: Self = Self { left: 12.0, right: 12.0, top: 8.0 };
    pub const NORMAL: Self = Self { left: 32.0, right: 32.0, top: 14.0 };
    pub const WIDE: Self = Self { left: 96.0, right: 96.0, top: 48.0 };

    /// Every margin is one Settings offers.
    pub fn valid(&self) -> bool {
        [self.left, self.right, self.top].iter().all(|m| MARGIN.contains(m))
    }
}

/// The margins of a printed page, in points on paper.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaperMargins {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl Default for PaperMargins {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl PaperMargins {
    /// Half an inch, three quarters and one inch.
    pub const NARROW: Self = Self::all(36.0);
    pub const NORMAL: Self = Self::all(54.0);
    pub const WIDE: Self = Self::all(72.0);

    const fn all(side: f32) -> Self {
        Self { left: side, right: side, top: side, bottom: side }
    }

    /// Every margin is one Settings offers.
    pub fn valid(&self) -> bool {
        [self.left, self.right, self.top, self.bottom].iter().all(|m| PAPER_MARGIN.contains(m))
    }
}

/// `zoom` as the whole percentage it is shown as, within [`ZOOM`].
pub fn whole_percent(zoom: f32) -> f32 {
    ((zoom * 100.0).round() / 100.0).clamp(*ZOOM.start(), *ZOOM.end())
}

/// Where the text goes in a pane, in points on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// From the pane's left edge to the text.
    pub left: f32,
    /// The width of the text.
    pub width: f32,
    /// From the top of the page to the text.
    pub top: f32,
}

impl Place {
    /// The column of text, from where the next thing would go in `ui`.
    pub fn column(&self, ui: &egui::Ui) -> egui::UiBuilder {
        let mut rect = ui.available_rect_before_wrap();
        rect.min.x = (rect.min.x + self.left).round();
        rect.max.x = rect.min.x + self.width;
        egui::UiBuilder::new().max_rect(rect)
    }
}

impl NoteLook {
    /// This look as a window can show it. egui panics on a letter wider than
    /// its glyph atlas, so very large text on a very dense or enlarged screen
    /// is zoomed less.
    pub fn fitted(mut self, ctx: &egui::Context) -> Self {
        // egui makes the atlas this wide.
        let atlas = ctx.input(|i| i.max_texture_side).min(16 * 1024) as f32;
        let widest = self.font_size * LARGEST * MAX_GLYPH_EM * ctx.pixels_per_point();
        self.zoom = self.zoom.min((atlas / widest).max(1.0));
        self
    }

    /// Where the text goes in a pane `pane` points wide.
    pub fn place(&self, pane: f32) -> Place {
        let zoom = self.zoom;
        let pane = pane / zoom;
        let m = self.margins;
        // Less margin in a narrow pane, where the text needs the room.
        let shrink = (pane / NARROW).clamp(0.0, 1.0);
        let page = pane.min(self.max_width + (Margins::NORMAL.left + Margins::NORMAL.right) * shrink);
        let sides = (m.left + m.right) * shrink;
        let shrink = if sides > page * MOST_MARGIN { shrink * page * MOST_MARGIN / sides } else { shrink };
        let left = (pane - page) / 2.0 + m.left * shrink;
        let width = page - (m.left + m.right) * shrink;
        Place { left: left * zoom, width: (width * zoom).max(1.0), top: m.top * zoom }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Settings;

    fn look(change: impl FnOnce(&mut NoteLook)) -> NoteLook {
        let mut look = Settings::default().note_look(Default::default());
        change(&mut look);
        look
    }

    fn at(look: &NoteLook, pane: f32) -> (f32, f32) {
        let p = look.place(pane);
        ((p.left * 10.0).round() / 10.0, (p.width * 10.0).round() / 10.0)
    }

    #[test]
    fn normal_margins_keep_the_column_width_and_centre_it() {
        let l = look(|_| ());
        assert_eq!(at(&l, 1200.0), (220.0, 760.0));
        // The window is the page once it is narrower.
        assert_eq!(at(&l, 700.0), (32.0, 636.0));
        // A small window leaves 5% on each side.
        assert_eq!(at(&l, 400.0), (20.0, 360.0));
        assert_eq!(at(&look(|l| l.max_width = 300.0), 500.0), (100.0, 300.0));
    }

    #[test]
    fn margins_move_the_text_edges_in_any_window() {
        for pane in [1600.0, 1200.0, 824.0, 700.0] {
            let normal = look(|_| ()).place(pane);
            let left = look(|l| l.margins.left = 132.0).place(pane);
            assert_eq!((left.left - normal.left, left.width - normal.width), (100.0, -100.0), "{pane}");
            let right = look(|l| l.margins.right = 132.0).place(pane);
            assert_eq!((right.left - normal.left, right.width - normal.width), (0.0, -100.0), "{pane}");
            let none = look(|l| (l.margins.left, l.margins.right) = (0.0, 0.0)).place(pane);
            assert_eq!((none.left - normal.left, none.width - normal.width), (-32.0, 64.0), "{pane}");
        }
    }

    #[test]
    fn the_text_keeps_half_the_page_and_stays_in_it() {
        for pane in [40.0, 200.0, 500.0, 900.0, 3000.0] {
            for zoom in [0.5, 1.0, 3.0] {
                for (left, right) in [(300.0, 300.0), (300.0, 0.0), (0.0, 300.0)] {
                    let l = look(|l| (l.zoom, l.max_width, l.margins.left, l.margins.right) = (zoom, 300.0, left, right));
                    let p = l.place(pane);
                    let page = (pane / zoom).min(364.0) * zoom;
                    assert!(p.width >= page * 0.45, "{pane} {zoom} {left} {right}: {p:?}");
                    assert!(p.left >= -0.01 && p.left + p.width <= pane + 0.01, "{pane} {zoom} {left} {right}: {p:?}");
                }
            }
        }
    }

    #[test]
    fn zoom_scales_the_whole_page() {
        let (one, two) = (look(|_| ()).place(1000.0), look(|l| l.zoom = 2.0).place(2000.0));
        assert_eq!((one.left * 2.0, one.width * 2.0, one.top * 2.0), (two.left, two.width, two.top));
        // Zoomed past the window's edges, the text wraps at the window.
        let wide = look(|l| l.zoom = 2.0).place(900.0);
        assert!(wide.width < 900.0 && wide.width > 750.0, "{wide:?}");
    }

    #[test]
    fn the_largest_letters_stay_within_the_glyph_atlas() {
        let ctx = egui::Context::default();
        let zoom = |font_size, density| {
            ctx.set_pixels_per_point(density);
            let _ = ctx.run_ui(egui::RawInput { max_texture_side: Some(8192), ..Default::default() }, |_| ());
            look(|l| (l.font_size, l.zoom) = (font_size, 3.0)).fitted(&ctx).zoom
        };
        assert_eq!([zoom(16.0, 1.0), zoom(16.0, 2.0), zoom(28.0, 3.0), zoom(40.0, 4.0)], [3.0, 3.0, 3.0, 3.0]);
        // The window at 500% on a dense screen, and the largest font.
        let extreme = zoom(40.0, 10.0);
        assert!((1.0..1.4).contains(&extreme), "{extreme}");
    }

    #[test]
    fn zoom_is_a_whole_percentage_in_range() {
        assert_eq!(whole_percent(1.104), 1.1);
        assert_eq!(whole_percent(0.1), 0.5);
        assert_eq!(whole_percent(9.0), 3.0);
    }
}

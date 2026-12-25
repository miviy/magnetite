//! Text beside pictures: the room pictures at the sides of the page take
//! from the lines next to them, and lines laid out around it.
//!
//! A line of text is one layout (a [`Galley`]) whose rows may be of
//! different widths: those beside a picture are narrower and start after it,
//! those below it have the whole width again. Rows keep their places in the
//! layout, so the caret, selection and clicks work as in any other.

use std::sync::Arc;

use eframe::egui::text::{ByteIndex, LayoutJob, LayoutSection};
use eframe::egui::{Galley, Rect, Vec2};

use super::links::Side;

/// The narrowest room text goes beside a picture in, in letter sizes. With
/// less, it goes on below.
const NARROWEST: f32 = 7.0;
/// Space between a picture and the text beside it, and below it, in letter
/// sizes.
const GAP: f32 = 0.9;
const GAP_BELOW: f32 = 0.35;

/// Room taken at one side of the page, down to `bottom`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Taken {
    width: f32,
    bottom: f32,
}

/// The pictures at the sides of a page `column` wide, while its lines are
/// placed from the top down.
#[derive(Clone, Copy, Debug)]
pub struct Floats {
    column: f32,
    /// The size of the text.
    size: f32,
    left: Option<Taken>,
    right: Option<Taken>,
}

impl Floats {
    pub fn new(column: f32, size: f32) -> Self {
        Self { column, size, left: None, right: None }
    }

    pub fn column(&self) -> f32 {
        self.column
    }

    /// The room taken at the left and the right at `y`.
    fn taken(&self, y: f32) -> (f32, f32) {
        let at = |t: Option<Taken>| t.filter(|t| y < t.bottom).map_or(0.0, |t| t.width);
        (at(self.left), at(self.right))
    }

    /// Below all of them, or `y` if that is further down.
    pub fn below(&self, y: f32) -> f32 {
        [self.left, self.right].into_iter().flatten().fold(y, |y, t| y.max(t.bottom))
    }

    /// How far in a list item's text starts, about: the page's own step for
    /// its level, and its mark.
    pub fn item_indent(&self, level: usize, step: f32) -> f32 {
        (level as f32 * self.size * step).min(self.column / 3.0) + self.size * 1.5
    }

    /// The first bottom of one past `y`.
    fn next(&self, y: f32) -> Option<f32> {
        [self.left, self.right].into_iter().flatten().map(|t| t.bottom).filter(|&b| b > y).reduce(f32::min)
    }


    /// Where a line of text at `y` can start: there, or below a picture that
    /// leaves too little room beside it for text `indent` further in.
    pub fn line(&self, mut y: f32, indent: f32) -> f32 {
        let narrowest = indent + self.size * NARROWEST;
        loop {
            let (left, right) = self.taken(y);
            match self.next(y) {
                Some(next) if left + right > 0.0 && self.column - left - right < narrowest => y = next,
                _ => return y,
            }
        }
    }

    /// Put a picture of `size` at `side`, at `y` or below what is in its
    /// way. Where it goes (from the page's left).
    pub fn put(&mut self, side: Side, mut y: f32, size: Vec2) -> Rect {
        loop {
            let (left, right) = self.taken(y);
            let mine = if side == Side::Left { left } else { right };
            if left + right == 0.0 || left + right + size.x <= self.column {
                let x = if side == Side::Left { mine } else { self.column - mine - size.x };
                let taken = if side == Side::Left { &mut self.left } else { &mut self.right };
                // Whole points, so the text beside it is as sharp as elsewhere.
                let width = (mine + size.x + self.size * GAP).ceil();
                let bottom = y + size.y + self.size * GAP_BELOW;
                // One beside another shares its room.
                let old = taken.filter(|_| mine > 0.0);
                *taken = Some(Taken { width, bottom: old.map_or(bottom, |t| t.bottom.max(bottom)) });
                return Rect::from_min_size(eframe::egui::pos2(x, y), size);
            }
            let Some(next) = self.next(y) else { return Rect::from_min_size(eframe::egui::pos2(0.0, y), size) };
            y = next;
        }
    }

    /// What is beside text whose first row starts at `y`.
    pub fn beside(&self, y: f32) -> Beside {
        let mut out = Beside::default();
        let mut at = y;
        for band in &mut out.0 {
            let (left, right) = self.taken(at);
            let Some(until) = self.next(at).filter(|_| left + right > 0.0) else { break };
            *band = Band { until: until - y, left, right };
            at = until;
        }
        out
    }
}

/// Rows that start above `until` (from the top of the text) have `left` and
/// `right` less room.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Band {
    until: f32,
    left: f32,
    right: f32,
}

/// The pictures beside one line of text: one at each side at most, so its
/// rows have up to three widths.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Beside([Band; 2]);

impl Beside {
    pub fn is_none(&self) -> bool {
        self.0[0].until <= 0.0
    }

    /// The same room for all rows, however far down they go: what a line
    /// with a bar beside it (a quote) has.
    pub fn throughout(mut self) -> Self {
        if !self.is_none() {
            self.0[0].until = f32::INFINITY;
            self.0[1] = Band::default();
        }
        self
    }

    /// How far right the first row starts.
    pub fn first_left(&self) -> f32 {
        if self.is_none() { 0.0 } else { self.0[0].left }
    }

    /// The least room a row of a text `width` wide has.
    pub fn narrowest(&self, width: f32) -> f32 {
        self.0.iter().filter(|b| b.until > 0.0).fold(width, |w, b| w.min(width - b.left - b.right)).max(1.0)
    }

    /// What a layout made with it is kept under.
    pub fn key(&self) -> [u32; 6] {
        let [a, b] = self.0;
        [a.until, a.left, a.right, b.until, b.left, b.right].map(f32::to_bits)
    }

    /// Lay out `job` with its rows around the pictures. `lay_out` lays out
    /// text of one width.
    pub fn layout(&self, job: LayoutJob, mut lay_out: impl FnMut(LayoutJob) -> Arc<Galley>) -> Arc<Galley> {
        if self.is_none() {
            return lay_out(job);
        }
        let width = job.wrap.max_width;
        let mut bands = self.0.iter().copied().filter(|b| b.until > 0.0);
        let mut band = bands.next().unwrap_or_default();
        let mut whole: Option<Galley> = None;
        let (mut y, mut at) = (0.0f32, 0usize);
        loop {
            let last = band.until <= y;
            let (left, right, until) = if last { (0.0, 0.0, f32::INFINITY) } else { (band.left, band.right, band.until) };
            let mut part = rest(&job, at);
            part.wrap.max_width = (width - left - right).max(1.0);
            let part = lay_out(part);
            // Half a point into the picture's room is not beside it.
            let fits = part.rows.iter().take_while(|r| y + r.pos.y < until - 0.5).count();
            let out = whole.get_or_insert_with(|| {
                let mut g = (*part).clone();
                (g.rows, g.rect, g.mesh_bounds) = (Vec::new(), Rect::ZERO, Rect::NOTHING);
                (g.num_vertices, g.num_indices) = (0, 0);
                g
            });
            let mut bottom = y;
            for row in &part.rows[..fits] {
                let mut row = row.clone();
                row.pos += Vec2::new(left, y);
                bottom = row.rect().bottom();
                out.rect |= row.rect();
                out.mesh_bounds |= row.visuals.mesh_bounds.translate(row.pos.to_vec2());
                out.num_vertices += row.visuals.mesh.vertices.len();
                out.num_indices += row.visuals.mesh.indices.len();
                let chars = row.char_count_including_newline().0;
                at += job.text[at..].chars().take(chars).map(char::len_utf8).sum::<usize>();
                out.rows.push(row);
            }
            if fits == part.rows.len() {
                break;
            }
            y = if fits == 0 { until } else { bottom };
            if y >= band.until - 0.5 {
                band = bands.next().unwrap_or_default();
            }
        }
        let mut whole = whole.unwrap_or_else(|| (*lay_out(job.clone())).clone());
        whole.job = Arc::new(job);
        Arc::new(whole)
    }
}

/// What is left of `job` from byte `at` on.
fn rest(job: &LayoutJob, at: usize) -> LayoutJob {
    if at == 0 {
        return job.clone();
    }
    let mut sections: Vec<LayoutSection> = Vec::new();
    for s in &job.sections {
        let (start, end) = (s.byte_range.start.0, s.byte_range.end.0);
        if end > at || (end == at && at == job.text.len()) {
            sections.push(LayoutSection {
                leading_space: if start >= at { s.leading_space } else { 0.0 },
                byte_range: ByteIndex(start.max(at) - at)..ByteIndex(end - at),
                format: s.format.clone(),
            });
        }
    }
    LayoutJob { text: job.text[at..].to_owned(), sections, wrap: job.wrap.clone(), ..*job }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, pos2, vec2, Color32, FontId};

    #[test]
    fn pictures_take_the_sides_and_lines_go_beside_or_below() {
        let mut f = Floats::new(400.0, 10.0);
        assert_eq!(f.line(5.0, 0.0), 5.0);
        assert!(f.beside(5.0).is_none());
        // A picture, 9 points of space beside it and 3.5 below.
        assert_eq!(f.put(Side::Left, 0.0, vec2(100.0, 50.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 50.0)));
        assert_eq!(f.beside(10.0).first_left(), 109.0);
        assert_eq!((f.below(10.0), f.below(80.0)), (53.5, 80.0));
        // One at the other side leaves the room between them.
        assert_eq!(f.put(Side::Right, 10.0, vec2(120.0, 100.0)).min, pos2(280.0, 10.0));
        assert_eq!(f.line(20.0, 0.0), 20.0);
        // Not for a line that starts far in.
        assert_eq!(f.line(20.0, 120.0), 53.5);
        // Too little room beside both: below the first.
        assert_eq!(f.put(Side::Left, 20.0, vec2(110.0, 10.0)).min, pos2(109.0, 20.0));
        assert_eq!(f.line(20.0, 0.0), 53.5);
        // And one too wide for what is left goes below them.
        assert_eq!(f.put(Side::Left, 20.0, vec2(390.0, 10.0)).min, pos2(0.0, 113.5));
    }

    fn lay_out(texts: &[(&str, Beside)], check: impl Fn(&str, &Galley, &Galley)) {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (text, beside) in texts {
                let mut job = LayoutJob::default();
                job.wrap.max_width = 300.0;
                // Styles that change in the middle of words.
                for (i, part) in text.split_inclusive('e').enumerate() {
                    job.append(part, 0.0, egui::TextFormat::simple(FontId::proportional(14.0), if i % 2 == 0 { Color32::WHITE } else { Color32::RED }));
                }
                if text.is_empty() {
                    job.append("", 0.0, egui::TextFormat::default());
                }
                let mut fonts = |job: LayoutJob| ui.fonts_mut(|f| f.layout_job(job));
                let plain = fonts(job.clone());
                check(text, &beside.layout(job, &mut fonts), &plain);
            }
        });
    }

    fn band(until: f32, left: f32, right: f32) -> Band {
        Band { until, left, right }
    }

    #[test]
    fn rows_go_around_the_pictures_and_keep_every_character() {
        let long = "One été sentence that goes on for a while so that it takes several rows of the page. ".repeat(5);
        let two = Beside([band(40.0, 150.0, 60.0), band(80.0, 0.0, 60.0)]);
        let texts = [
            (long.as_str(), two),
            ("", two),
            ("short", two),
            ("a line\n\nand another one that is long enough to wrap beside it\n", two),
            (long.as_str(), Beside([band(0.4, 100.0, 0.0), band(60.0, 0.0, 200.0)])),
            (long.as_str(), two.throughout()),
        ];
        lay_out(&texts, |text, g, plain| {
            assert_eq!(g.text(), text);
            assert_eq!(g.end(), plain.end(), "{text}");
            let rows: usize = g.rows.iter().map(|r| r.char_count_including_newline().0).sum();
            assert_eq!(rows, text.chars().count(), "{text}");
            let shown: String = g.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| g.chr)).collect();
            assert_eq!(shown, text.replace('\n', ""), "every character once, in order");
            assert!(g.rows.windows(2).all(|r| r[1].pos.y >= r[0].rect().bottom() - 1.0), "rows follow one another");
            // Each character's place finds it again.
            for i in 0..=text.chars().count() {
                let c = egui::text::CCursor::new(i);
                let at = g.pos_from_cursor(c);
                assert_eq!(g.pos_from_cursor(g.cursor_from_pos(at.center().to_vec2())), at, "{text} at {i}");
            }
        });
        lay_out(&texts[..1], |_, g, _| {
            for row in &g.rows {
                let (left, right) = if row.pos.y < 39.5 { (150.0, 240.0) } else if row.pos.y < 79.5 { (0.0, 240.0) } else { (0.0, 300.0) };
                let end = row.glyphs.iter().rev().find(|g| g.chr != ' ').map_or(0.0, |g| g.max_x()) + row.pos.x;
                assert!(row.pos.x == left && end <= right + 1.0, "{:?} {end}", row.pos);
            }
            assert!(g.rows.last().unwrap().pos.y > 80.0);
        });
        // Nothing beside it: the very same layout.
        lay_out(&[(long.as_str(), Beside::default())], |_, g, plain| assert_eq!(g, plain));
    }
}

//! Code in notes: its colours, the bar over a code block, and what Enter,
//! Tab and Backspace do in one. Formatted editing, source editing, the
//! reading view and code files share it, so code looks and behaves the same
//! in all of them. What the parts of code are comes from [`syntax`].

use std::{
    borrow::Cow,
    hash::{Hash, Hasher},
    ops::Range,
    sync::Arc,
};

use eframe::egui::{
    self, cache::FramePublisher, pos2, text::LayoutJob, vec2, Align2, Color32, CursorIcon, FontId, Galley, Id, Label, Pos2, Rect, Response, Sense, Stroke, StrokeKind, TextFormat, UiBuilder,
};

use super::{
    lines,
    markdown::{
        commands::{byte_range, selection_after},
        quote_prefix_once, Paint,
    },
    syntax::{self, Language},
};
use crate::{
    icons::{self, Icon},
    model::{CodeBlocks, CODE_LANGUAGE_LAST, CODE_SIZE_PCT},
    theme::{self, Colors},
    widgets,
};

/// Room beside, above and below the code in a block at 100% zoom.
const PAD: egui::Vec2 = vec2(12.0, 9.0);
/// The buttons and the scroll bar take the whole press: one that takes only
/// clicks would leave the drag to the code under it, whose caret would move.
/// Not a stop for the Tab key.
const PRESS: Sense = Sense::CLICK.union(Sense::DRAG);
/// A block of more bytes than this (some 3,000 lines) has no colours, so
/// typing in it stays quick.
const LONG_BLOCK: usize = 128 * 1024;
/// How long the copy button says that it copied.
const COPIED: f64 = 1.6;
/// Lightness contrast (APCA) code's colours keep to what is behind them,
/// whatever colours the theme or the user picked, and comments', which may
/// stand back.
const READS: f32 = 45.0;
const COMMENT_READS: f32 = 34.0;

/// How code looks: the theme's colours and Settings > Notes > Code blocks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Look {
    /// Size of the code's letters.
    pub size: f32,
    /// Size of the text in the bar and of the line numbers.
    small: f32,
    /// Room beside, above and below the code.
    pad: egui::Vec2,
    pub text: Color32,
    weak: Color32,
    border: Color32,
    fill: Color32,
    accent: Color32,
    done: Color32,
    /// By [`syntax::Tok`]; `None` with highlighting off.
    colors: Option<[Color32; 8]>,
    /// The language and copy button have a bar of their own over the code.
    pub bar: bool,
    pub numbers: bool,
    pub wrap: bool,
}

/// What of the code of a block has colours: all of it, unless it is very long.
pub(crate) fn lit(code: &str) -> Range<usize> {
    0..if code.len() <= LONG_BLOCK { code.len() } else { 0 }
}

/// `wanted` moved towards `text` until it reads on `bg`.
fn readable(wanted: Color32, text: Color32, bg: Color32, least: f32) -> Color32 {
    (0..=5).map(|step| theme::mix(wanted, text, step as f32 * 0.2)).find(|c| widgets::text_contrast(*c, bg).abs() >= least).unwrap_or(text)
}

impl Look {
    /// `size`: of the note's text; `fill`: what is behind the code.
    pub(crate) fn new(c: &Colors, fill: Color32, size: f32, cfg: &CodeBlocks) -> Self {
        let pct = cfg.size.clamp(*CODE_SIZE_PCT.start(), *CODE_SIZE_PCT.end());
        let color = |wanted, least| readable(wanted, c.text, fill, least);
        // In the order of `Tok`.
        let colors = || {
            [
                color(c.comment, COMMENT_READS),
                color(c.string, READS),
                color(c.number, READS),
                color(c.keyword, READS),
                color(c.types, READS),
                color(c.function, READS),
                color(c.success, READS),
                color(c.danger, READS),
            ]
        };
        Self {
            size: size * f32::from(pct) / 100.0,
            small: (size * 0.78).max(9.0),
            pad: PAD,
            text: c.text,
            weak: color(c.muted, COMMENT_READS),
            border: c.border,
            fill,
            accent: c.accent,
            done: color(c.success, READS),
            colors: cfg.highlight.then(colors),
            bar: cfg.bar,
            numbers: cfg.line_numbers,
            wrap: cfg.wrap,
        }
    }

    /// The same, `zoom` times as large.
    pub(crate) fn zoomed(self, zoom: f32) -> Self {
        Self { size: self.size * zoom, small: self.small * zoom, pad: self.pad * zoom, ..self }
    }

    /// Black on white, without colours.
    #[cfg(test)]
    pub(crate) fn plain(size: f32) -> Self {
        let cfg = CodeBlocks { highlight: false, ..Default::default() };
        Self::new(&theme::colors(false), Color32::WHITE, size, &cfg)
    }

    /// The same for text that isn't only code (a quote with code in it):
    /// without a bar over it or numbers beside its lines.
    pub(crate) fn bare(self) -> Self {
        Self { bar: false, numbers: false, ..self }
    }

    /// Code in a block: with more room between its lines than prose has.
    pub(crate) fn format(&self) -> TextFormat {
        TextFormat { font_id: FontId::monospace(self.size), color: self.text, line_height: Some((self.size * 1.45).round()), ..Default::default() }
    }

    /// Add `code` to `job` in the colours of `language`, otherwise like
    /// `base`, with find's matches marked. Only what is in `lit` (bytes) gets
    /// colours: every colour change costs time in the layout.
    pub(crate) fn append(&self, job: &mut LayoutJob, paint: &mut Paint, code: &str, language: Option<&Language>, base: &TextFormat, lit: Range<usize>) {
        let mut at = 0;
        if let (Some(colors), Some(language)) = (self.colors, language) {
            // What comes after can't change how these parts read.
            let read = code.get(..lit.end).unwrap_or(code);
            for (range, tok) in syntax::spans(language, read) {
                if range.end <= lit.start {
                    continue;
                }
                let (Some(plain), Some(part)) = (code.get(at..range.start), code.get(range.clone())) else { continue };
                paint.append(job, plain, base);
                paint.append(job, part, &TextFormat { color: colors[tok as usize], ..base.clone() });
                at = range.end;
            }
        }
        paint.append(job, code.get(at..).unwrap_or(""), base);
    }

    /// The code of a block, laid out to `wrap` or, when lines don't wrap,
    /// however wide it is.
    pub(crate) fn job(&self, code: &str, language: Option<&Language>, wrap: f32, paint: &mut Paint) -> LayoutJob {
        let mut job = LayoutJob::default();
        job.text.reserve(code.len());
        job.wrap.max_width = if self.wrap { wrap.max(1.0) } else { f32::INFINITY };
        job.keep_trailing_whitespace = true;
        self.append(&mut job, paint, code, language, &self.format(), lit(code));
        if code.is_empty() {
            job.append("", 0.0, self.format());
        }
        job
    }

    /// The parts of a block `width` wide, from its top-left corner, with no
    /// code in it yet ([`Frame::hold`]). `code`: to make room for the
    /// numbers of its lines.
    pub(crate) fn frame(&self, ui: &egui::Ui, width: f32, code: &str) -> Frame {
        let bar = if self.bar { self.bar_height() } else { 0.0 };
        let gutter = if self.numbers {
            let digit = ui.fonts_mut(|f| f.glyph_width(&FontId::monospace(self.small), '0'));
            let lines = code.bytes().filter(|b| *b == b'\n').count() + 1;
            // Room for two digits at least, so the code doesn't move sideways
            // when the tenth line is typed.
            digit * lines.max(10).to_string().len() as f32 + self.pad.x
        } else {
            0.0
        };
        let top = if self.bar { bar + self.pad.y * 0.3 } else { self.pad.y };
        let left = (self.pad.x + gutter).min(width / 2.0);
        let view = Rect::from_min_max(pos2(left, top), pos2((width - self.pad.x).max(left + 1.0), top));
        Frame { all: Rect::from_min_size(Pos2::ZERO, vec2(width, top + self.pad.y)), view }
    }

    fn bar_height(&self) -> f32 {
        (self.small * 2.1).round()
    }

    /// The block behind the code.
    pub(crate) fn paint_frame(&self, painter: &egui::Painter, rect: Rect) {
        painter.rect(rect, theme::radius(), self.fill, Stroke::new(1.0, self.border), StrokeKind::Inside);
    }

    /// The numbers of the lines on screen, left of the code. `at`: where the
    /// code's galley is drawn; `left`: where the code's view starts.
    pub(crate) fn paint_numbers(&self, painter: &egui::Painter, galley: &Galley, at: Pos2, left: f32) {
        let clip = painter.clip_rect();
        let font = FontId::monospace(self.small);
        let mut number = 0;
        let mut starts = true;
        for row in &galley.rows {
            if starts {
                number += 1;
                let y = at.y + row.min_y();
                if y > clip.bottom() {
                    break;
                }
                if at.y + row.max_y() >= clip.top() {
                    // Level with the code's letters, which are larger.
                    let y = y + (self.size - self.small) * 0.85;
                    painter.text(pos2(left - self.pad.x, y), Align2::RIGHT_TOP, number, font.clone(), self.weak);
                }
            }
            starts = row.ends_with_newline;
        }
    }

    /// The language and the copy button: in the block's bar or, without one,
    /// over its corner while the pointer is on it. `pick`: the language is a
    /// button that changes it, held down while `Some(true)`. Neither button
    /// is a stop for the Tab key, which types in code.
    pub(crate) fn paint_bar(&self, ui: &egui::Ui, frame: Rect, id: Id, info: &str, pick: Option<bool>, code: impl FnOnce() -> String) -> Clicked {
        let floating = !self.bar;
        if floating && pick != Some(true) && !ui.rect_contains_pointer(frame) {
            return Clicked::Nothing;
        }
        let painter = ui.painter();
        let font = FontId::proportional(self.small);
        // Someone else's note can name a language of any length.
        let name = widgets::ellipsize(&syntax::label(info), 32);
        let name = painter.layout_no_wrap(name, font, self.weak);
        let height = (self.small * 1.75).round();
        let arrow = if pick.is_some() { self.small } else { 0.0 };
        let pad = self.small * 0.5;
        let language = vec2(name.size().x + arrow + 2.0 * pad, height);
        let copy = vec2(height * 1.15, height);
        let gap = (self.bar_height() - height) / 2.0 + 1.0;
        let (language, copy) = if floating {
            let copy = Rect::from_min_size(frame.right_top() + vec2(-copy.x - 5.0, 5.0), copy);
            let language = Rect::from_min_size(copy.min - vec2(language.x, 0.0), language);
            let both = language.union(copy).expand(1.0);
            painter.rect(both, theme::radius(), self.fill, Stroke::new(1.0, self.border), StrokeKind::Inside);
            (language, copy)
        } else {
            let copy = Rect::from_min_size(frame.right_top() + vec2(-copy.x - gap, gap), copy);
            (Rect::from_min_size(frame.min + vec2(self.pad.x - pad, gap), language), copy)
        };
        let mark = |rect: Rect, r: &Response, held: bool| {
            if held || r.hovered() {
                painter.rect_filled(rect, theme::radius().min(5.0), self.text.gamma_multiply(if held { 0.12 } else { 0.08 }));
            }
        };
        let picked = pick.map(|open| {
            let r = ui.interact(language, id.with("language"), PRESS).on_hover_cursor(CursorIcon::PointingHand);
            mark(language, &r, open);
            let at = pos2(language.right() - pad - arrow * 0.35, language.center().y);
            icons::paint_sized(painter, at, Icon::Chevron, self.weak, self.small * 0.95);
            r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Language: {}", syntax::label(info))));
            r.on_hover_text("Change the language")
        });
        painter.galley(pos2(language.left() + pad, language.center().y - name.size().y / 2.0), name, self.weak);
        let copied = copy_button(ui, self, copy, id.with("copy"), mark, code);
        match picked.filter(Response::clicked) {
            Some(_) => Clicked::Language(language),
            None if copied => Clicked::Copy,
            None => Clicked::Nothing,
        }
    }
}

/// Everything the layout of a block's code depends on: the code and its
/// language (hashed), the look, the width it wraps to, the screen's scale and
/// the fonts.
#[derive(Clone, Copy, PartialEq)]
struct Shape {
    look: Look,
    wrap: f32,
    scale: f32,
    fonts: u64,
}

/// Laid out blocks of the reading view, kept while they are on the page: a
/// long block is read and laid out once, not in every frame.
type Blocks = FramePublisher<u64, (Shape, Arc<Galley>)>;

impl Look {
    fn galley(&self, ui: &egui::Ui, code: &str, language: Option<&Language>, wrap: f32) -> Arc<Galley> {
        let mut key = std::collections::hash_map::DefaultHasher::new();
        (language.map(|l| l.id), code).hash(&mut key);
        let key = key.finish();
        let shape = Shape { look: *self, wrap: if self.wrap { wrap } else { 0.0 }, scale: ui.ctx().pixels_per_point(), fonts: theme::font_generation() };
        let kept = ui.memory_mut(|m| m.caches.cache::<Blocks>().get(&key).filter(|(s, _)| *s == shape).map(|(_, g)| Arc::clone(g)));
        let galley = kept.unwrap_or_else(|| {
            let job = self.job(code, language, wrap, &mut Paint::none());
            ui.fonts_mut(|f| f.layout_job(job))
        });
        ui.memory_mut(|m| m.caches.cache::<Blocks>().set(key, (shape, Arc::clone(&galley))));
        galley
    }

    /// A code block to read: its text can be selected and copied.
    pub(crate) fn show(&self, ui: &mut egui::Ui, id: Id, info: &str, code: &str) {
        let width = ui.available_width();
        let frame = self.frame(ui, width, code);
        let galley = self.galley(ui, code, syntax::of_block(info), frame.view.width());
        let frame = frame.hold(galley.size().y);
        let (rect, _) = ui.allocate_exact_size(frame.all.size(), Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let frame = frame.translate(rect.min.to_vec2());
        self.paint_frame(ui.painter(), frame.all);
        let room = overflow(self, galley.size().x, frame.view.width());
        let offset = ui.data(|d| d.get_temp::<Scrolled>(id)).map_or(0.0, |s| s.0).clamp(0.0, room);
        let at = frame.view.min - vec2(offset, 0.0);
        if self.numbers {
            self.paint_numbers(ui.painter(), &galley, at, frame.view.left());
        }
        let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(Rect::from_min_size(at, galley.size())));
        child.set_clip_rect(frame.view.expand(1.0).intersect(ui.clip_rect()));
        child.add(Label::new(galley).selectable(true));
        let now = scroll_bar(ui, self, frame.view, id.with("scroll"), room, offset);
        if now != offset {
            ui.data_mut(|d| d.insert_temp(id, Scrolled(now)));
            ui.ctx().request_repaint();
        }
        self.paint_bar(ui, frame.all, id, info, None, || code.to_owned());
    }
}

/// How far a block of the reading view is scrolled sideways.
#[derive(Clone, Copy)]
struct Scrolled(f32);

/// Another note is in the reading view: its blocks start from the left.
pub(crate) fn scroll_back(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove_by_type::<Scrolled>());
}

/// What was clicked in a block's bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Clicked {
    Nothing,
    /// The code is on the clipboard.
    Copy,
    /// The language, whose button is there on screen.
    Language(Rect),
}

/// Where the parts of a code block are.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    /// The whole block.
    pub all: Rect,
    /// What the code is seen through.
    pub view: Rect,
}

impl Frame {
    /// The block with code of this height in it.
    pub(crate) fn hold(mut self, height: f32) -> Self {
        self.all.max.y += height;
        self.view.max.y += height;
        self
    }

    pub(crate) fn translate(self, by: egui::Vec2) -> Self {
        Self { all: self.all.translate(by), view: self.view.translate(by) }
    }
}

/// How far code scrolls sideways in a view `view` wide: room for the caret
/// after the longest line is part of it.
pub(crate) fn overflow(look: &Look, code: f32, view: f32) -> f32 {
    if look.wrap || code <= view { 0.0 } else { code + look.size - view }
}

/// The nearest offset to `offset` that shows what is `x` into the code.
pub(crate) fn reveal(look: &Look, offset: f32, x: f32, view: f32) -> f32 {
    // With the letters next to it, if there is room for them.
    let near = (look.size * 1.2).min(view / 3.0);
    offset.max(x + near - view).min((x - near).max(0.0))
}

/// Copies the code when clicked, then says so for a moment.
fn copy_button(ui: &egui::Ui, look: &Look, rect: Rect, id: Id, mark: impl Fn(Rect, &Response, bool), code: impl FnOnce() -> String) -> bool {
    let r = ui.interact(rect, id, PRESS).on_hover_cursor(CursorIcon::PointingHand);
    mark(rect, &r, false);
    let now = ui.input(|i| i.time);
    let clicked = r.clicked();
    if clicked {
        copy(ui.ctx(), &code());
        ui.data_mut(|d| d.insert_temp(id, now));
    }
    let left = ui.data(|d| d.get_temp::<f64>(id)).map_or(0.0, |at| COPIED - (now - at));
    let copied = left > 0.0;
    if copied {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(left));
    }
    let (icon, color) = if copied { (Icon::Check, look.done) } else { (Icon::Copy, look.weak) };
    icons::paint_sized(ui.painter(), rect.center(), icon, color, look.small * 1.2);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Copy code"));
    r.on_hover_text(if copied { "Copied" } else { "Copy code" });
    clicked
}

/// Put `code` on the clipboard, without the Windows line endings a file may
/// have: what it is pasted into brings its own.
pub(crate) fn copy(ctx: &egui::Context, code: &str) {
    ctx.copy_text(code.replace("\r\n", "\n"));
}

/// A thin bar under code wider than its block: where it is scrolled to, and
/// dragged to scroll, as the wheel does over the code. `view`: the code's, on
/// screen; `room`: how far it scrolls. Returns the new offset.
pub(crate) fn scroll_bar(ui: &egui::Ui, look: &Look, view: Rect, id: Id, room: f32, offset: f32) -> f32 {
    if room <= 0.0 {
        return 0.0;
    }
    let mut offset = offset;
    if ui.rect_contains_pointer(view.expand2(look.pad)) {
        // Only sideways, so scrolling the note over a block goes on.
        offset -= ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.x));
    }
    let track = Rect::from_min_max(pos2(view.left(), view.bottom() + 1.0), pos2(view.right(), view.bottom() + look.pad.y - 1.0));
    let size = (view.width() * view.width() / (view.width() + room)).max(24.0).min(view.width());
    let travel = (view.width() - size).max(1.0);
    let r = ui.interact(track, id, PRESS);
    if let Some(p) = r.interact_pointer_pos() {
        let handle = track.left() + offset / room * travel;
        if ui.input(|i| i.pointer.primary_pressed()) && !(handle..handle + size).contains(&p.x) {
            // Pressed beside the handle: it goes there.
            offset = (p.x - track.left() - size / 2.0) / travel * room;
        } else {
            offset += r.drag_delta().x / travel * room;
        }
    }
    let offset = offset.clamp(0.0, room);
    let live = r.hovered() || r.dragged();
    let handle = Rect::from_center_size(
        pos2(track.left() + offset / room * travel + size / 2.0, track.center().y),
        vec2(size, if live { 6.0 } else { 4.0 }),
    );
    ui.painter().rect_filled(handle, 3.0, look.text.gamma_multiply(if live { 0.45 } else { 0.22 }));
    offset
}

// ---------------------------------------------------------------------------
// Typing
// ---------------------------------------------------------------------------

const SPACES: [&str; 2] = ["  ", "    "];

/// One level of indentation in `code`: the one Settings names or, on
/// Automatic, what the code already uses, else its language's. `quotes`: how
/// many block quotes the code is in, whose markers start its lines.
pub(crate) fn unit(cfg: &CodeBlocks, language: Option<&Language>, code: &str, quotes: u8) -> &'static str {
    match cfg.indent.as_str() {
        "2" => return SPACES[0],
        "4" => return SPACES[1],
        "tab" => return "\t",
        _ => {}
    }
    // A blank line says nothing.
    let lines = || code.lines().take(400).map(|line| unquoted(line, quotes)).filter(|line| !line.trim().is_empty());
    if lines().any(|line| line.starts_with('\t')) {
        return "\t";
    }
    let depths = || lines().map(|line| line.len() - line.trim_start_matches(' ').len());
    // What every line has is the list item's the code is in, or that of the
    // place it was copied from. One space lines up a comment's stars.
    let shared = depths().min().unwrap_or(0);
    match depths().map(|n| n - shared).filter(|n| *n > 1).min().unwrap_or(usize::MAX) {
        usize::MAX => language.map_or(SPACES[1], |l| l.indent),
        2 | 3 => SPACES[0],
        _ => SPACES[1],
    }
}

/// A line of code without the markers of the block quotes it is in.
fn unquoted(line: &str, quotes: u8) -> &str {
    (0..quotes).fold(line, |line, _| quote_prefix_once(line))
}

/// Languages where a line ending in a colon starts a deeper part.
const COLON_OPENS: &[&str] = &["python", "yaml"];

/// Enter in code: a line with the indentation of the one it is typed in, one
/// level deeper after an opening bracket. A closing bracket right after the
/// caret goes on a line of its own. `quotes`: how many block quotes the code
/// is in, whose markers the new line gets too.
pub(crate) fn enter(text: &mut String, selection: Range<usize>, newline: &str, unit: &str, language: Option<&Language>, quotes: u8) -> Range<usize> {
    let r = byte_range(text, selection);
    let start = text[..r.start].rfind('\n').map_or(0, |n| n + 1);
    let before = &text[start..r.start];
    let code = unquoted(before, quotes);
    let indent = before[..before.len() - code.trim_start_matches([' ', '\t']).len()].to_owned();
    let last = before.trim_end().chars().last();
    let colon = language.is_some_and(|l| COLON_OPENS.contains(&l.id));
    let deeper = matches!(last, Some('{' | '(' | '[')) || (colon && last == Some(':'));
    let closes = matches!((last, text[r.end..].chars().next()), (Some('{'), Some('}')) | (Some('('), Some(')')) | (Some('['), Some(']')));
    let mut typed = format!("{newline}{indent}{}", if deeper { unit } else { "" });
    let caret = r.start + typed.len();
    if closes {
        typed.push_str(newline);
        typed.push_str(&indent);
    }
    text.replace_range(r, &typed);
    selection_after(text, caret..caret)
}

/// Whether Enter at the end of `code` leaves the block, as on the second
/// blank line in a row: the length of the code without those lines.
pub(crate) fn leaves(code: &str, caret: usize) -> Option<usize> {
    let tail = &code[code.trim_end().len()..];
    // Only from the very end, and with two line breaks behind the caret.
    (caret == code.chars().count() && tail.matches('\n').count() >= 2).then(|| {
        let kept = code.trim_end_matches([' ', '\t']);
        let kept = kept.strip_suffix('\n').map_or(kept, |k| k.strip_suffix('\r').unwrap_or(k)).trim_end_matches([' ', '\t']);
        kept.strip_suffix('\n').map_or(kept, |k| k.strip_suffix('\r').unwrap_or(k)).len()
    })
}

/// The code in a text that can hold more than it: only it is indented.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Body {
    /// Where the code is, whole lines of it, in bytes.
    pub at: Range<usize>,
    /// How many block quotes it is in, whose markers start its lines.
    pub quotes: u8,
}

impl Body {
    /// All of `text`, as in a block's own field.
    pub(crate) fn all(text: &str) -> Self {
        Self { at: 0..text.len(), quotes: 0 }
    }

    /// Whether byte `at` of a text `len` long is in the code. Its end is,
    /// unless something follows: then the closing fence starts there.
    pub(crate) fn holds(&self, at: usize, len: usize) -> bool {
        self.at.contains(&at) || (at == self.at.end && at == len)
    }
}

/// Tab in code: indents selected lines, or types spaces up to the next level.
pub(crate) fn tab(text: &mut String, selection: Range<usize>, unit: &str, body: &Body) -> Range<usize> {
    let r = byte_range(text, selection.clone());
    if text[r.clone()].contains('\n') {
        return shift(text, selection, unit, body, false);
    }
    if !body.holds(r.start, text.len()) {
        return selection;
    }
    let start = text[..r.start].rfind('\n').map_or(0, |n| n + 1);
    let line = text[start..].split('\n').next().unwrap_or_default();
    // Never in front of the quote's markers: that would end the quote.
    let code = start + line.len() - unquoted(line, body.quotes).len();
    let from = r.start.max(code);
    let before = &text[code..from];
    let part = if before.bytes().all(|b| b == b' ') && !unit.starts_with('\t') { &unit[before.len() % unit.len().max(1)..] } else { unit };
    text.replace_range(from..r.end.max(from), part);
    let caret = from + part.len();
    selection_after(text, caret..caret)
}

/// Indents the lines of code a selection touches, or takes a level off them.
pub(crate) fn shift(text: &mut String, selection: Range<usize>, unit: &str, body: &Body, less: bool) -> Range<usize> {
    let len = text.len();
    let skip = |at: usize, line: &str| body.holds(at, len).then(|| line.len() - unquoted(line, body.quotes).len());
    if less { lines::outdent_where(text, selection, unit, skip) } else { lines::indent_where(text, selection, unit, skip) }
}

/// How many characters Backspace takes off before `caret`: a whole level of
/// a line's leading spaces.
pub(crate) fn backspace(code: &str, caret: usize, unit: &str, quotes: u8) -> usize {
    let at = byte_range(code, caret..caret).start;
    let start = code[..at].rfind('\n').map_or(0, |n| n + 1);
    let before = unquoted(&code[start..at], quotes);
    if before.is_empty() || !before.bytes().all(|b| b == b' ') {
        return 1;
    }
    let width = if unit.starts_with('\t') { 4 } else { unit.len().max(1) };
    (before.len() - 1) % width + 1
}

/// The fence around `code`: longer than any run of backticks starting a line
/// in it, so nothing in the code ends the block.
fn fence(code: &str) -> String {
    let run = |line: &str| line.trim_start().bytes().take_while(|b| *b == b'`').count();
    "`".repeat(code.lines().map(run).max().unwrap_or(0).max(2) + 1)
}

/// A new code block holding `code`, and where in it (bytes) the code is.
pub(crate) fn block(code: &str, info: &str, newline: &str) -> (String, Range<usize>) {
    let fence = fence(code);
    let code = lines::with_newlines(code, newline);
    let head = format!("{fence}{info}{newline}");
    let at = head.len()..head.len() + code.len();
    (format!("{head}{code}{newline}{fence}"), at)
}

/// The info string a new code block after byte `at` of `text` gets: as
/// Settings says, a language or that of the last block before it.
pub(crate) fn new_info(cfg: &CodeBlocks, text: &str, at: usize) -> String {
    if cfg.language != CODE_LANGUAGE_LAST {
        return syntax::find(&cfg.language).map_or(String::new(), |l| l.id.to_owned());
    }
    super::markdown::last_code_info(text.get(..at).unwrap_or(text)).map_or(String::new(), |info| syntax::named(info).to_owned())
}

/// What a block of `info` shows before any code is in it.
pub(crate) fn hint(info: &str) -> Cow<'static, str> {
    match syntax::of_block(info) {
        Some(l) => Cow::Owned(format!("Type or paste {}", l.name)),
        None => Cow::Borrowed("Type or paste code"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::syntax::Tok;

    fn chars(s: &str) -> usize {
        s.chars().count()
    }

    /// `|` marks the caret, or both ends of the selection.
    fn at(marked: &str) -> (String, Range<usize>) {
        let first = chars(&marked[..marked.find('|').expect("a caret")]);
        let last = chars(&marked[..marked.rfind('|').expect("a caret")]);
        (marked.replace('|', ""), first..if last > first { last - 1 } else { last })
    }

    fn shown(text: &str, sel: Range<usize>) -> String {
        let r = byte_range(text, sel);
        if r.is_empty() { format!("{}|{}", &text[..r.start], &text[r.end..]) } else { format!("{}|{}|{}", &text[..r.start], &text[r.clone()], &text[r.end..]) }
    }

    #[test]
    fn enter_keeps_the_indentation_and_goes_deeper_after_an_opening_bracket() {
        let python = syntax::find("python");
        let press = |marked: &str, newline: &str, language| {
            let (mut text, sel) = at(marked);
            let sel = enter(&mut text, sel, newline, "    ", language, 0);
            shown(&text, sel)
        };
        assert_eq!(press("    let é = 1;|", "\n", None), "    let é = 1;\n    |");
        assert_eq!(press("  fn a() {|", "\n", None), "  fn a() {\n      |");
        assert_eq!(press("  fn a() {|}", "\r\n", None), "  fn a() {\r\n      |\r\n  }");
        assert_eq!(press("def a():|", "\n", python), "def a():\n    |");
        assert_eq!(press("Note:|", "\n", None), "Note:\n|");
        assert_eq!(press("a |b\nc| d", "\n", None), "a \n| d");
        // From inside the indentation only what is before the caret.
        assert_eq!(press("  |  x", "\n", None), "  \n  |  x");
        // In a quote the new line is quoted too; elsewhere `>` is code.
        let (mut text, sel) = at("> def a():|");
        let sel = enter(&mut text, sel, "\n", "    ", python, 1);
        assert_eq!(shown(&text, sel), "> def a():\n>     |");
        assert_eq!(press("> a|", "\n", None), "> a\n|");
    }

    #[test]
    fn enter_on_a_second_blank_line_leaves_without_them() {
        assert_eq!(leaves("a\n\n", 3), Some(1));
        assert_eq!(leaves("a\r\n    \r\n    ", chars("a\r\n    \r\n    ")), Some(1));
        assert_eq!(leaves("a\n", 2), None);
        assert_eq!(leaves("a\n\n", 2), None);
        assert_eq!(leaves("a\n\nb", 4), None);
        assert_eq!(leaves("\n\n", 2), Some(0));
        assert_eq!(leaves("a\n\n\n", 4), Some(2));
        assert_eq!(leaves("", 0), None);
    }

    #[test]
    fn tab_and_backspace_work_in_levels() {
        let press = |marked: &str, unit: &str| {
            let (mut text, sel) = at(marked);
            let all = Body::all(&text);
            let sel = tab(&mut text, sel, unit, &all);
            shown(&text, sel)
        };
        assert_eq!(press("|x", "    "), "    |x");
        assert_eq!(press("  |x", "    "), "    |x");
        assert_eq!(press("x|", "    "), "x    |");
        assert_eq!(press("|x", "\t"), "\t|x");
        assert_eq!(press("|a\nb|", "  "), "|  a\n  b|");
        assert_eq!(backspace("        x", 8, "    ", 0), 4);
        assert_eq!(backspace("      x", 6, "    ", 0), 2);
        assert_eq!(backspace("  é", 3, "  ", 0), 1);
        assert_eq!(backspace("\t\tx", 2, "\t", 0), 1);
        assert_eq!(backspace("a\n", 2, "    ", 0), 1);
        assert_eq!(backspace(">     x", 6, "    ", 1), 4);
        assert_eq!(backspace("> x", 2, "    ", 1), 1);
    }

    #[test]
    fn only_the_code_of_a_block_is_indented_and_its_quote_stays_whole() {
        let press = |marked: &str, act: fn(&mut String, Range<usize>, &str, &Body) -> Range<usize>| {
            let (mut text, sel) = at(marked);
            let body = super::super::markdown::code_at(&text, byte_range(&text, sel.clone()).start).expect("in a block").1;
            let sel = act(&mut text, sel, "  ", &body);
            shown(&text, sel)
        };
        let more = |text: &mut String, sel: Range<usize>, unit: &str, body: &Body| shift(text, sel, unit, body, false);
        let less = |text: &mut String, sel: Range<usize>, unit: &str, body: &Body| shift(text, sel, unit, body, true);
        // The closing fence and what follows it stay where they are.
        assert_eq!(press("```\n|a\nb\n```\n- c|", tab), "```\n|  a\n  b\n```\n- c|");
        assert_eq!(press("```\n|a\nb\n```\n- c|", more), "```\n|  a\n  b\n```\n- c|");
        assert_eq!(press("```\na\n|```", tab), "```\na\n|```");
        assert_eq!(press("```\na\n|```", more), "```\na\n|```");
        assert_eq!(press("```\n  a\n    |b\n  ```\n  c|", less), "```\n  a\n  |b\n  ```\n  c|");
        // A block that isn't closed goes on to the end, blank or not.
        assert_eq!(press("```\na\n|", tab), "```\na\n  |");
        // Quoted code is indented after the quote's markers.
        assert_eq!(press("> ```\n> |a\n> \n> b|\n> ```", tab), "> ```\n> |  a\n> \n>   b|\n> ```");
        assert_eq!(press("> ```\n> a|\n> ```", more), "> ```\n>   a|\n> ```");
        assert_eq!(press("> ```\n>   a|\n> ```", less), "> ```\n> a|\n> ```");
        assert_eq!(press("> ```\n> |a\n> ```", tab), "> ```\n>   |a\n> ```");
        assert_eq!(press("> ```\n|> a\n> ```", tab), "> ```\n>   |a\n> ```");
    }

    #[test]
    fn a_level_is_what_the_code_uses_then_its_languages() {
        let auto = CodeBlocks::default();
        let js = syntax::find("js");
        assert_eq!(unit(&auto, js, "a", 0), "  ");
        assert_eq!(unit(&auto, None, "a", 0), "    ");
        assert_eq!(unit(&auto, js, "a {\n    b\n        c\n}", 0), "    ");
        assert_eq!(unit(&auto, None, "a\n  b\n    c", 0), "  ");
        assert_eq!(unit(&auto, js, "/*\n * a\n */", 0), "  ");
        assert_eq!(unit(&auto, None, "  a {\n      b\n  }", 0), "    ", "in a list item");
        assert_eq!(unit(&auto, js, "    a\n    b", 0), "  ");
        assert_eq!(unit(&auto, js, "a\n\tb", 0), "\t");
        assert_eq!(unit(&auto, js, "> a\n> \tb", 1), "\t");
        assert_eq!(unit(&auto, syntax::find("go"), "", 0), "\t");
        assert_eq!(unit(&CodeBlocks { indent: "4".into(), ..auto.clone() }, js, "a\n\tb", 0), "    ");
        // A value this version doesn't know is Automatic.
        assert_eq!(unit(&CodeBlocks { indent: "8".into(), ..auto }, js, "a", 0), "  ");
    }

    #[test]
    fn nothing_in_a_new_block_ends_it() {
        let (text, at) = block("a\n```\nb", "rust", "\r\n");
        assert_eq!(text, "````rust\r\na\r\n```\r\nb\r\n````");
        assert_eq!(&text[at], "a\r\n```\r\nb");
        assert_eq!(block("", "", "\n").0, "```\n\n```");
    }

    #[test]
    fn a_new_block_takes_the_language_settings_name() {
        let note = "```py\na\n```\n\n~~~ {.rust}\nb\n~~~\n\n```\nplain\n```\n";
        let mut cfg = CodeBlocks::default();
        assert_eq!(new_info(&cfg, note, note.len()), "");
        assert_eq!(new_info(&cfg, note, note.find("```\nplain").unwrap()), "rust");
        assert_eq!(new_info(&cfg, note, 12), "py");
        assert_eq!(new_info(&cfg, note, 0), "");
        cfg.language = "go".into();
        assert_eq!(new_info(&cfg, note, 12), "go");
        cfg.language = String::new();
        assert_eq!(new_info(&cfg, note, 12), "");
        cfg.language = "no such language".into();
        assert_eq!(new_info(&cfg, note, 12), "");
    }

    #[test]
    fn code_reads_in_every_theme() {
        for theme in theme::THEMES {
            let c = theme.colors;
            let fill = theme::code_fill(&c, theme.dark);
            let look = Look::new(&c, fill, 16.0, &CodeBlocks::default());
            for (i, color) in look.colors.expect("highlighting is on").into_iter().enumerate() {
                let least = if i == Tok::Comment as usize { COMMENT_READS } else { READS };
                let contrast = widgets::text_contrast(color, fill).abs();
                assert!(contrast >= least, "{}: colour {i} reads {contrast}", theme.id);
            }
        }
    }
}

//! Showing a note's images: the room they take in the editor's laid-out
//! text, the pictures, cards for files that can't be shown, and the menus
//! that act on them. The reading view draws the same tiles.
//!
//! Nothing here touches the disk: [`ImageCache`]'s worker reads the files.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, pos2, vec2, Align, Color32, Galley, Id, Label, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2};

use super::attach;
use super::cache::{ImageCache, Probe};
use super::links::{self, Shown, Side};
use crate::icons::{self, Icon};
use crate::model::{ImageDisplay, Settings};
use crate::notes::markdown::{self, commands};

/// Room above and below a line's images in the editor.
const PAD_TOP: f32 = 6.0;
const PAD_BOTTOM: f32 = 10.0;
/// Space between images on one line.
const SPACING: f32 = 8.0;
/// The placeholder for a picture whose size isn't known yet.
const LOADING_W: f32 = 320.0;
const LOADING_H: f32 = 120.0;
/// Cards about files that can't be shown.
const CARD_W: f32 = 460.0;
pub(crate) const CARD_H: f32 = 86.0;
const CANDIDATE_H: f32 = 24.0;
const NOTE_H: f32 = 20.0;
/// Most found files a card lists.
const MAX_CANDIDATES: usize = 3;
/// The largest hover preview.
const PREVIEW_W: f32 = 360.0;
const PREVIEW_H: f32 = 300.0;
/// Widths the Size menu sets, in points.
pub const SIZES: [(&str, u16); 3] = [("Small", 240), ("Medium", 480), ("Large", 720)];

/// Widest a picture with text beside it is, in percent of the column, until
/// it is given a size.
pub(crate) const BESIDE_PCT: u8 = 45;
/// The largest a picture is under the pointer while it is moved.
const CARRIED: f32 = 160.0;

/// How images are shown (from Settings).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub display: ImageDisplay,
    /// Widest a picture is, as a percentage of the text column.
    pub width_pct: u8,
    /// Tallest a picture is, in points at 100% zoom.
    pub max_height: f32,
    /// The zoom of the page the pictures are on.
    pub zoom: f32,
    /// Text goes beside the pictures that have a side.
    pub beside: bool,
    /// Pictures are resized and moved with the mouse.
    pub mouse: bool,
}

impl Look {
    pub fn of(s: &Settings, zoom: f32) -> Self {
        Self { display: s.image_display, width_pct: s.image_width, max_height: s.image_max_height, zoom, beside: s.image_beside, mouse: s.image_mouse }
    }

    /// The side `embed` is shown at, with text beside it.
    pub fn side(&self, embed: &Embed) -> Option<Side> {
        embed.shown.side.filter(|_| self.beside && self.display == ImageDisplay::Inline && !embed.cell)
    }
}

/// An image embed in the note and the file it names.
#[derive(Clone, Debug, PartialEq)]
pub struct Embed {
    /// Byte ranges in the note: the whole `![alt](dest)`, the alt text and
    /// everything between the parentheses.
    pub markup: Range<usize>,
    pub alt: Range<usize>,
    pub dest: Range<usize>,
    /// The note line it is on (0 in the reading view, which doesn't need it).
    pub line: usize,
    /// Character range of the markup (empty in the reading view).
    pub chars: Range<usize>,
    /// `None` for a web or data URL, which Magnetite never fetches.
    pub file: Option<PathBuf>,
    /// What is written after the alt text: `![photo|left|300](…)`.
    pub shown: Shown,
    /// It is in a table row.
    pub cell: bool,
}

impl Embed {
    fn new(text: &str, refs: (Range<usize>, Range<usize>, Range<usize>), line: usize, chars: Range<usize>, root: &Path, note: &str) -> Self {
        let (markup, alt, dest) = refs;
        let file = links::parse_destination(&text[dest.clone()]).and_then(|d| attach::resolve_file(root, note, &d.target));
        let start = text[..markup.start].rfind('\n').map_or(0, |i| i + 1);
        let cell = text[start..].trim_start().starts_with('|');
        let shown = links::read_alt(&text[alt.clone()], cell).1;
        Self { markup, alt, dest, line, chars, file, shown, cell }
    }

    fn relink(&self, text: &str) -> Relink {
        Relink { dest: text.get(self.dest.clone()).unwrap_or_default().to_owned(), near: self.markup.start, mark: None }
    }
}

/// Every image embed in the note at `note` (relative to `root`).
pub fn embeds(text: &str, root: &Path, note: &str) -> Vec<Embed> {
    let refs = markdown::images(text);
    let mut out = Vec::with_capacity(refs.len());
    let (mut byte, mut ch) = (0, 0);
    for r in refs {
        ch += text[byte..r.markup.start].chars().count();
        byte = r.markup.start;
        let chars = ch..ch + text[r.markup.clone()].chars().count();
        out.push(Embed::new(text, (r.markup, r.alt, r.dest), r.line, chars, root, note));
    }
    out
}

/// The embed whose alt text and destination are the slices `alt` and `dest`
/// of `text`, as the reading view's tokenizer hands them out. `None` for
/// text that was copied rather than sliced.
pub fn embed_in(text: &str, alt: &str, dest: &str, root: &Path, note: &str) -> Option<Embed> {
    let start = offset_in(text, alt)?;
    let alt_range = start..start + alt.len();
    let dest_start = offset_in(text, dest)?;
    if dest_start != alt_range.end + 2 {
        return None;
    }
    let dest_range = dest_start..dest_start + dest.len();
    let markup = start.checked_sub(2)?..dest_range.end + 1;
    if !text.get(markup.clone())?.starts_with("![") {
        return None;
    }
    Some(Embed::new(text, (markup, alt_range, dest_range), 0, 0..0, root, note))
}

/// Where the slice `part` starts in `text`, if it is a slice of it.
fn offset_in(text: &str, part: &str) -> Option<usize> {
    let offset = (part.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
    (offset + part.len() <= text.len()).then_some(offset)
}

/// The link of an image that names no file (a web address), as written.
pub fn link_text(embed: &Embed, text: &str) -> Option<String> {
    let raw = text.get(embed.dest.clone())?;
    let span = links::parse_destination(raw)?.span;
    let token = raw[span].trim();
    let token = token.strip_prefix('<').and_then(|t| t.strip_suffix('>')).unwrap_or(token);
    Some(token.to_owned())
}

/// The embed whose markup holds the character at `index`.
pub fn embed_at_char(embeds: &[Embed], index: usize) -> Option<&Embed> {
    let i = embeds.partition_point(|e| e.chars.end <= index);
    embeds.get(i).filter(|e| e.chars.contains(&index))
}

/// What to show for an image file.
#[derive(Clone, Debug, PartialEq)]
enum Tile {
    Picture([u32; 2]),
    Loading,
    Missing,
    Unsupported,
    Broken(String),
}

fn tile(cache: &mut ImageCache, ctx: &egui::Context, file: &Path, root: &Path) -> Tile {
    match cache.probe(ctx, file, root) {
        Probe::Pending => Tile::Loading,
        Probe::Size(size) => match cache.decode_error(file) {
            Some(why) => Tile::Broken(why.to_owned()),
            None => Tile::Picture(size),
        },
        Probe::Missing => Tile::Missing,
        Probe::Unsupported => Tile::Unsupported,
        Probe::Broken(why) => Tile::Broken(why),
    }
}

/// The size to show a picture of `px` pixels at in a column `column` points
/// wide. A pixel is a point at 100% zoom, as on the web. A width written in
/// the note wins over the largest size in Settings, but never exceeds the
/// column.
pub fn picture_size(px: [u32; 2], width: Option<f32>, column: f32, look: &Look) -> Vec2 {
    let (w0, h0) = (px[0].max(1) as f32, px[1].max(1) as f32);
    let limit = match width {
        Some(_) => column,
        None => column * f32::from(look.width_pct) / 100.0,
    };
    let mut w = (width.unwrap_or(w0) * look.zoom).min(limit).max(1.0);
    let mut h = w * h0 / w0;
    let max_height = look.max_height * look.zoom;
    if width.is_none() && h > max_height {
        h = max_height;
        w = h * w0 / h0;
    }
    vec2(w.round().max(1.0), h.round().max(1.0))
}

fn tile_size(tile: &Tile, embed: &Embed, column: f32, look: &Look, cache: &ImageCache) -> Vec2 {
    let card_w = column.clamp(1.0, CARD_W);
    let width = cache.held.as_ref().and_then(|h| h.width_of(embed)).or(embed.shown.width);
    let share = if look.side(embed).is_some() { look.width_pct.min(BESIDE_PCT) } else { look.width_pct };
    let look = &Look { width_pct: share, ..*look };
    match tile {
        Tile::Picture(px) => picture_size(*px, width, column, look),
        Tile::Loading => vec2(
            (column * f32::from(look.width_pct) / 100.0).min(width.unwrap_or(LOADING_W) * look.zoom).max(1.0),
            LOADING_H.min(look.max_height) * look.zoom,
        ),
        Tile::Missing => {
            let found = embed.file.as_deref().and_then(|f| cache.found(f)).filter(|f| !f.searching);
            let extra = match found {
                Some(f) if f.candidates.is_empty() => NOTE_H,
                Some(f) => CANDIDATE_H * f.candidates.len().min(MAX_CANDIDATES) as f32,
                None => 0.0,
            };
            vec2(card_w, CARD_H + extra)
        }
        Tile::Unsupported | Tile::Broken(_) => vec2(card_w, CARD_H),
    }
}

/// Offsets of tiles of `sizes` placed left to right, wrapping at `column`,
/// and the height they take.
pub(crate) fn flow(sizes: &[Vec2], column: f32) -> (Vec<Vec2>, f32) {
    let mut out = Vec::with_capacity(sizes.len());
    let (mut x, mut y, mut row) = (0.0f32, 0.0f32, 0.0f32);
    for s in sizes {
        if x > 0.0 && x + s.x > column {
            y += row + SPACING;
            x = 0.0;
            row = 0.0;
        }
        out.push(vec2(x, y));
        x += s.x + SPACING;
        row = row.max(s.y);
    }
    (out, if sizes.is_empty() { 0.0 } else { y + row })
}

/// Everything drawing a note's images needs.
pub struct Pictures<'a> {
    pub cache: &'a mut ImageCache,
    pub root: &'a Path,
    pub note: &'a str,
    pub look: Look,
    pub accent: Color32,
    pub warn: Color32,
    /// The note line the caret is on: its images are outlined.
    pub caret_line: Option<usize>,
    /// Drawings can be edited here.
    pub draw: bool,
    /// Clicks and menu choices from this frame.
    pub out: Vec<Request>,
    /// What the mouse can do with a picture in this view.
    pub hands: Hands,
}

/// What the mouse can do with pictures besides clicking them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hands {
    None,
    Resize,
    /// Also drag them to another place in the text.
    Move,
}

/// The picture held with the mouse, by where its markup starts in the note.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    pub at: usize,
    pub by: Grip,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grip {
    /// Its corner or edge: the width it has now, in points at 100% zoom, and
    /// had before.
    Size { width: f32, was: f32 },
    /// The picture itself, `grab` from its top left corner. `dropped`: it was
    /// let go of in this frame.
    Whole { grab: Vec2, dropped: bool },
}

impl Held {
    fn width_of(&self, embed: &Embed) -> Option<f32> {
        match self.by {
            Grip::Size { width, .. } if self.at == embed.markup.start => Some(width),
            _ => None,
        }
    }
}

impl Pictures<'_> {
    fn is_drawing(&self, file: &Path) -> bool {
        self.draw && self.cache.is_drawing(file)
    }
}

/// The images of an editor note, sized: (line, embed index, size).
pub fn sized(pics: &mut Pictures<'_>, ctx: &egui::Context, embeds: &[Embed], column: f32) -> Vec<(usize, usize, Vec2)> {
    embeds.iter().enumerate().filter_map(|(i, e)| Some((e.line, i, size_of(pics, ctx, e, column)?))).collect()
}

/// The room the image of `embed` takes in a column `column` points wide:
/// the picture, its placeholder or a card. `None` when it names no file.
pub fn size_of(pics: &mut Pictures<'_>, ctx: &egui::Context, embed: &Embed, column: f32) -> Option<Vec2> {
    let t = tile(pics.cache, ctx, embed.file.as_deref()?, pics.root);
    Some(tile_size(&t, embed, column, &pics.look, pics.cache))
}

/// Where an image goes, relative to the galley it was placed in.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub embed: usize,
    pub rect: Rect,
}

/// `base` with room opened below each line that has images (`items`, from
/// [`sized`], in line order), and where each image goes. Rows below a gap
/// move down, so the caret, selection and clicks stay right: the widget
/// reads row positions, never recomputes them.
pub fn open_gaps(base: &Arc<Galley>, items: &[(usize, usize, Vec2)], column: f32) -> (Arc<Galley>, Vec<Placed>) {
    if items.is_empty() {
        return (Arc::clone(base), Vec::new());
    }
    let mut galley = (**base).clone();
    let mut placed = Vec::with_capacity(items.len());
    let last = galley.rows.len().saturating_sub(1);
    let (mut shift, mut line, mut next) = (0.0f32, 0usize, 0usize);
    for (i, row) in galley.rows.iter_mut().enumerate() {
        row.pos.y += shift;
        if !row.ends_with_newline && i != last {
            continue; // a wrapped line continues on the next row
        }
        while next < items.len() && items[next].0 < line {
            next += 1;
        }
        let start = next;
        while next < items.len() && items[next].0 == line {
            next += 1;
        }
        if start < next {
            let group = &items[start..next];
            let sizes: Vec<Vec2> = group.iter().map(|g| g.2).collect();
            let (offsets, height) = flow(&sizes, column);
            let top = row.rect().bottom() + PAD_TOP;
            for (g, off) in group.iter().zip(offsets) {
                placed.push(Placed { embed: g.1, rect: Rect::from_min_size(pos2(off.x, top + off.y), g.2) });
            }
            shift += PAD_TOP + height + PAD_BOTTOM;
        }
        if row.ends_with_newline {
            line += 1;
        }
    }
    galley.rect.max.y += shift;
    galley.mesh_bounds.max.y += shift;
    (Arc::new(galley), placed)
}

/// What a click or menu choice on an image asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Open the file in the app the system uses for it.
    Open(PathBuf),
    /// Draw on in the drawing the file holds.
    EditDrawing(Relink, PathBuf),
    /// Show the file in the file manager.
    Reveal(PathBuf),
    /// Ask for a file to use for a missing image.
    Locate(Relink),
    /// Use this file for the image, kept as Settings say.
    Use(Relink, PathBuf),
    /// Keep a copy of the linked file with the note.
    CopyIn(Relink, PathBuf),
    /// Change the note's text (resize, remove); the editor makes it with undo.
    Change(Change),
    /// Put the caret at this character (in the editor).
    Caret(usize),
}

/// Which image to point at another file. The note may change while the
/// file is found and copied: the editor marks the image's place and
/// follows it through edits; without that mark (the note was reopened),
/// the image with this destination nearest where it was is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relink {
    /// Everything between its parentheses, as written.
    pub dest: String,
    /// Byte offset of its markup when asked.
    pub near: usize,
    /// The editor's mark on the image (see `marks`).
    pub mark: Option<u64>,
}

/// A replacement in the note's text, made only if the text there still
/// reads `expect`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub range: Range<usize>,
    pub expect: String,
    pub text: String,
}

impl Change {
    /// Whether the text still reads as when the change was made.
    pub fn applies_to(&self, text: &str) -> bool {
        text.get(self.range.clone()) == Some(self.expect.as_str())
    }

    pub fn as_edit(&self) -> links::Edit {
        links::Edit { range: self.range.clone(), text: self.text.clone() }
    }
}

/// Set the image's width (points), or go back to the Settings size.
pub fn resize(embed: &Embed, text: &str, width: Option<f32>) -> Option<Change> {
    show_as(embed, text, Shown { width, ..embed.shown })
}

/// Put text beside the picture, or the picture on a line of its own.
pub fn put_beside(embed: &Embed, text: &str, side: Option<Side>) -> Option<Change> {
    show_as(embed, text, Shown { side, ..embed.shown })
}

fn show_as(embed: &Embed, text: &str, shown: Shown) -> Option<Change> {
    let alt = text.get(embed.alt.clone())?;
    let new = links::write_alt(alt, shown, embed.cell);
    (new != alt).then(|| Change { range: embed.alt.clone(), expect: alt.to_owned(), text: new })
}

/// Take the image out of the note: its whole line when nothing else is on
/// it. The file itself stays.
pub fn removal(embed: &Embed, text: &str) -> Option<Change> {
    text.get(embed.markup.clone())?;
    let line_start = text[..embed.markup.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[embed.markup.end..].find('\n').map_or(text.len(), |i| embed.markup.end + i);
    let alone = text[line_start..embed.markup.start].trim().is_empty() && text[embed.markup.end..line_end].trim().is_empty();
    let range = if !alone {
        embed.markup.clone()
    } else if line_end < text.len() {
        line_start..line_end + 1
    } else if line_start > 0 {
        let line_break = if text[..line_start].ends_with("\r\n") { 2 } else { 1 };
        line_start - line_break..line_end
    } else {
        line_start..line_end
    };
    Some(Change { expect: text[range.clone()].to_owned(), range, text: String::new() })
}

/// Move the picture to a line of its own above the line that starts at byte
/// `to` (or to the end of the text), shown at `side`. The edits, in order,
/// and where its markup is after them; `None` when nothing changes, or when
/// the text is no longer the one `embed` was found in.
pub fn moved(embed: &Embed, text: &str, to: usize, side: Option<Side>) -> Option<(Vec<links::Edit>, usize)> {
    let is = |range: Range<usize>, part: &str| text.get(range) == Some(part);
    let there = is(embed.markup.start..embed.alt.start, "![") && is(embed.alt.end..embed.dest.start, "](") && is(embed.dest.end..embed.markup.end, ")");
    if !there || to > text.len() || !(to == 0 || to == text.len() || text.as_bytes()[to - 1] == b'\n') {
        return None;
    }
    let out = removal(embed, text)?.range;
    let alt = links::write_alt(text.get(embed.alt.clone())?, Shown { side, ..embed.shown }, embed.cell);
    // Out of a table its pipes are plain ones again.
    let alt = if embed.cell { links::write_alt(links::read_alt(&alt, true).0, Shown { side, ..embed.shown }, false) } else { alt };
    let line_start = text[..embed.markup.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[embed.markup.end..].find('\n').map_or(text.len(), |i| embed.markup.end + i + 1);
    let alone = out != embed.markup;
    if alone && (to == line_start || to == line_end) {
        // It stays where it is.
        let change = put_beside(embed, text, side)?;
        return Some((vec![change.as_edit()], embed.markup.start));
    }
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    // The lines it goes between, once it is taken out of where it was.
    let above = text.get(..to)?;
    let above = if out.end == to { &text[..out.start] } else { above };
    let below = text.get(to..)?;
    let below = if out.start == to { &text[out.end..] } else { below };
    let above = above.lines().next_back().unwrap_or_default().trim_start();
    let below = below.lines().next().unwrap_or_default().trim();
    let mut new = String::new();
    if to == text.len() && !text.is_empty() && !text.ends_with('\n') {
        new.push_str(nl);
    }
    // Other apps read a line right under a table or quote as part of it.
    if above.starts_with(['|', '>']) {
        new.push_str(nl);
    }
    let start = new.len();
    new.push_str(&links::markup(&alt, &text[embed.dest.clone()]));
    if to < text.len() || text.ends_with('\n') {
        new.push_str(nl);
        // And a line of dashes or equals signs under text as a heading's.
        if !below.is_empty() && (below.bytes().all(|b| b == b'-') || below.bytes().all(|b| b == b'=')) {
            new.push_str(nl);
        }
    }
    let put = links::Edit { range: to..to, text: new };
    let cut = links::Edit { range: out.clone(), text: String::new() };
    Some(if to <= out.start { (vec![put, cut], to + start) } else { (vec![cut, put], to - out.len() + start) })
}

/// Insert `markup` at the caret (a character index) on a line of its own.
/// Returns the change and where the caret goes: the start of the line after.
/// On an empty line the picture goes above it and the empty line stays, so
/// a blank line between paragraphs still parts them.
pub fn insertion(text: &str, caret: usize, markup: &str) -> (Change, usize) {
    let at = commands::byte_at(text, caret);
    let (before, after) = text.split_at(at);
    let line_start = before.is_empty() || before.ends_with('\n');
    // Line breaks it adds are the kind the note uses.
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut insert = String::with_capacity(markup.len() + 4);
    if !line_start {
        insert.push_str(nl);
    }
    insert.push_str(markup);
    let line_break = ["\r\n", "\n"].into_iter().find(|b| after.starts_with(b));
    let skip = match line_break {
        Some(b) if line_start => {
            insert.push_str(b);
            0
        }
        // The caret moves past the line break already there.
        Some(b) => b.len(),
        None => {
            insert.push_str(nl);
            0
        }
    };
    let caret = caret + insert.chars().count() + skip;
    (Change { range: at..at, expect: String::new(), text: insert }, caret)
}

/// The bytes naming the file in the link of the image `relink` names: the
/// image with that destination nearest where it was.
pub fn relink_span(text: &str, relink: &Relink) -> Option<Range<usize>> {
    let refs = markdown::images(text);
    let r = refs.iter().filter(|r| text[r.dest.clone()] == relink.dest).min_by_key(|r| r.markup.start.abs_diff(relink.near))?;
    dest_span(text, r)
}

/// The link of the only image with the destination `dest`.
pub fn only_span(text: &str, dest: &str) -> Option<Range<usize>> {
    let refs = markdown::images(text);
    let mut same = refs.iter().filter(|r| text[r.dest.clone()] == *dest);
    let one = same.next()?;
    same.next().is_none().then(|| dest_span(text, one))?
}

fn dest_span(text: &str, r: &markdown::ImageRef) -> Option<Range<usize>> {
    let span = links::parse_destination(text.get(r.dest.clone())?)?.span;
    Some(r.dest.start + span.start..r.dest.start + span.end)
}

/// Point the image named by `relink` at `dest` (a formatted destination):
/// the image whose link is at `span` when its mark followed it there
/// unchanged, else the nearest one that still has the destination it had.
pub fn relink_change(text: &str, relink: &Relink, span: Option<Range<usize>>, dest: &str) -> Option<Change> {
    let range = match span {
        Some(span) => markdown::images(text).iter().any(|r| dest_span(text, r).as_ref() == Some(&span)).then_some(span)?,
        None => relink_span(text, relink)?,
    };
    Some(Change { expect: text.get(range.clone())?.to_owned(), range, text: dest.to_owned() })
}

/// "Show in Finder", or what the file manager is called elsewhere.
pub fn reveal_label(ctx: &egui::Context) -> &'static str {
    if ctx.os() == egui::os::OperatingSystem::Mac {
        "Show in Finder"
    } else {
        "Show in file manager"
    }
}

/// A file's path as people read it: inside the notes folder relative to
/// it, in the home folder from `~`.
fn shown_path(file: &Path, root: &Path) -> String {
    if let Ok(rel) = file.strip_prefix(root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    if !cfg!(windows) {
        if let Some(rel) = links::home_dir().and_then(|home| file.strip_prefix(home).ok().map(Path::to_path_buf)) {
            return format!("~/{}", rel.display());
        }
    }
    file.display().to_string()
}

fn file_name(file: &Path) -> String {
    file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Draw the image of `embed` in `rect` and handle the pointer on it.
pub fn draw(ui: &mut Ui, rect: Rect, embed: &Embed, text: &str, pics: &mut Pictures<'_>) {
    let Some(file) = embed.file.clone() else { return };
    // One in the hand is let go of where it was drawn, also if the page
    // scrolled that away.
    let held = pics.cache.held.is_some_and(|h| h.at == embed.markup.start);
    if !ui.clip_rect().intersects(rect) && !held {
        return;
    }
    let ctx = ui.ctx().clone();
    let id = ui.id().with(("note-image", embed.markup.start));
    match tile(pics.cache, &ctx, &file, pics.root) {
        Tile::Picture(_) => picture(ui, rect, id, embed, text, &file, pics),
        Tile::Loading => {
            ui.painter().rect_filled(rect, 6.0, ui.visuals().faint_bg_color);
        }
        t => card(ui, rect, id, embed, text, &file, &t, pics),
    }
}

fn picture(ui: &mut Ui, rect: Rect, id: Id, embed: &Embed, text: &str, file: &Path, pics: &mut Pictures<'_>) {
    let sense = if pics.hands == Hands::Move { Sense::click_and_drag() } else { Sense::click() };
    let response = ui.interact(rect, id, sense);
    let grips = grips(ui, rect, id, &response, embed, text, pics);
    let ppp = ui.ctx().pixels_per_point();
    let fit = [(rect.width() * ppp).ceil() as u32, (rect.height() * ppp).ceil() as u32];
    match pics.cache.texture(ui.ctx(), file, fit) {
        Some(texture) => {
            let sized = egui::load::SizedTexture::new(texture.id(), rect.size());
            let carried = response.dragged();
            let faded = if carried { Color32::from_white_alpha(70) } else { Color32::WHITE };
            egui::Image::from_texture(sized).corner_radius(4).tint(faded).paint_at(ui, rect);
            if let Some(p) = response.hover_pos().or_else(|| ui.ctx().pointer_interact_pos()).filter(|_| carried) {
                carry(ui, p, rect.size(), egui::load::SizedTexture::new(texture.id(), rect.size()));
            }
        }
        None => {
            ui.painter().rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
        }
    }
    let at_caret = pics.caret_line.is_some_and(|l| l == embed.line);
    if at_caret || response.hovered() || grips {
        let color = if at_caret { pics.accent } else { ui.visuals().widgets.hovered.bg_stroke.color };
        ui.painter().rect_stroke(rect.expand(2.0), 6.0, Stroke::new(1.5, color), StrokeKind::Outside);
    }
    if grips {
        paint_grip(ui, rect, embed, pics);
    }
    if response.double_clicked() && pics.is_drawing(file) {
        pics.out.push(Request::EditDrawing(embed.relink(text), file.to_path_buf()));
    } else if response.double_clicked() {
        pics.out.push(Request::Open(file.to_path_buf()));
    } else if response.clicked() {
        pics.out.push(Request::Caret(embed.chars.end));
    }
    // The bar under a selected one is where its name would be.
    if pics.cache.held.is_none() && !at_caret {
        response.clone().on_hover_text(file_name(file));
    }
    response.context_menu(|ui| picture_menu(ui, embed, text, file, pics));
}

/// The corner a picture is resized by: away from the side it is at.
fn corner(rect: Rect, side: Option<Side>) -> egui::Pos2 {
    if side == Some(Side::Right) { rect.left_bottom() } else { rect.right_bottom() }
}

/// Let the mouse resize the picture by its free corner and edge, or take it
/// to move it. Whether the corner is shown.
fn grips(ui: &Ui, rect: Rect, id: Id, picture: &egui::Response, embed: &Embed, text: &str, pics: &mut Pictures<'_>) -> bool {
    if pics.hands == Hands::None {
        return false;
    }
    // Source editing shows every picture from the left.
    let side = pics.look.side(embed).filter(|_| pics.hands == Hands::Move);
    let corner = corner(rect, side);
    let edge = Rect::from_x_y_ranges(corner.x - 5.0..=corner.x + 5.0, rect.top()..=corner.y);
    // They take clicks too, or the text under them would.
    let edge = ui.interact(edge, id.with("edge"), Sense::click_and_drag());
    let tip = ui.interact(Rect::from_center_size(corner, vec2(18.0, 18.0)), id.with("corner"), Sense::click_and_drag());
    if edge.clicked() || tip.clicked() {
        pics.out.push(Request::Caret(embed.chars.end));
    }
    let at = embed.markup.start;
    // Esc ends a drag before anything here runs, and may be taken by then:
    // only a button let go drops the picture.
    let cancelled = ui.input(|i| !i.pointer.primary_released() || i.key_pressed(egui::Key::Escape));
    for (grip, whole) in [(&edge, false), (&tip, true)] {
        if grip.hovered() || grip.dragged() {
            ui.ctx().set_cursor_icon(match (whole, side) {
                (false, _) => egui::CursorIcon::ResizeHorizontal,
                (true, Some(Side::Right)) => egui::CursorIcon::ResizeNeSw,
                (true, _) => egui::CursorIcon::ResizeNwSe,
            });
        }
        let now = rect.width() / pics.look.zoom;
        if grip.drag_started_by(egui::PointerButton::Primary) {
            pics.cache.hold(Some(Held { at, by: Grip::Size { width: now, was: now } }));
        }
        let Some(Held { at: held, by: Grip::Size { was, .. } }) = pics.cache.held else { continue };
        if held != at {
            continue;
        }
        if grip.drag_stopped() {
            if !cancelled && (now - was).abs() >= 1.0 {
                pics.out.extend(resize(embed, text, Some(now)).map(Request::Change));
            }
            pics.cache.hold(None);
            ui.ctx().request_repaint();
        } else if let Some(p) = grip.interact_pointer_pos().filter(|_| grip.dragged()) {
            // From the corner that stays, along the picture's own shape.
            let to = vec2(if side == Some(Side::Right) { rect.right() - p.x } else { p.x - rect.left() }, p.y - rect.top());
            let (w, h) = (rect.width().max(1.0), rect.height().max(1.0));
            let wide = if whole { (to.x * w + to.y * h) / (w * w + h * h) * w } else { to.x };
            let width = (wide / pics.look.zoom).clamp(f32::from(*links::WIDTHS.start()), f32::from(*links::WIDTHS.end()));
            if pics.cache.held != Some(Held { at, by: Grip::Size { width, was } }) {
                pics.cache.hold(Some(Held { at, by: Grip::Size { width, was } }));
                ui.ctx().request_repaint();
            }
        }
    }
    if picture.drag_started_by(egui::PointerButton::Primary) {
        let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(rect.center());
        pics.cache.hold(Some(Held { at, by: Grip::Whole { grab: from - rect.min, dropped: false } }));
    } else if let Some(Held { at: held, by: Grip::Whole { grab, dropped: false } }) = pics.cache.held.filter(|h| h.at == at) {
        if picture.drag_stopped() {
            pics.cache.hold((!cancelled).then_some(Held { at: held, by: Grip::Whole { grab, dropped: true } }));
        } else if picture.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }
    let sizing = pics.cache.held.is_some_and(|h| h.width_of(embed).is_some());
    sizing || pics.cache.held.is_none() && (picture.hovered() || edge.hovered() || tip.hovered())
}

/// The corner a picture is resized by and, while it is, its width.
fn paint_grip(ui: &Ui, rect: Rect, embed: &Embed, pics: &Pictures<'_>) {
    let corner = corner(rect, pics.look.side(embed).filter(|_| pics.hands == Hands::Move));
    ui.painter().rect(Rect::from_center_size(corner, vec2(9.0, 9.0)), 2.0, pics.accent, Stroke::new(1.5, Color32::WHITE), StrokeKind::Outside);
    if pics.cache.held.is_none() {
        return;
    }
    let visuals = ui.visuals();
    let label = format!("{:.0} wide", rect.width() / pics.look.zoom);
    let galley = ui.painter().layout_no_wrap(label, egui::FontId::proportional(12.0), visuals.strong_text_color());
    let place = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - 16.0), galley.size() + vec2(12.0, 6.0));
    ui.painter().rect(place, 5.0, visuals.window_fill, Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color), StrokeKind::Inside);
    ui.painter().galley(place.center() - galley.size() / 2.0, galley, visuals.strong_text_color());
}

/// A small copy of the picture under the pointer while it is moved.
fn carry(ui: &Ui, at: egui::Pos2, size: Vec2, texture: egui::load::SizedTexture) {
    let scale = (CARRIED / size.x.max(size.y)).min(1.0);
    let rect = Rect::from_min_size(at + vec2(10.0, 10.0), size * scale);
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::new("note-image-carried")));
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    painter.image(texture.id, rect, uv, Color32::from_white_alpha(190));
}

/// The sizes a picture can be given. The choice made.
fn size_choices(ui: &mut Ui, embed: &Embed, text: &str, short: bool) -> Option<Change> {
    let current = embed.shown.width.map(|w| w.round() as u16);
    let mut pick = None;
    for (name, width) in SIZES {
        if ui.selectable_label(current == Some(width), name).clicked() {
            pick = Some(Some(f32::from(width)));
        }
    }
    if ui
        .selectable_label(current.is_none(), if short { "Default" } else { "Default size" })
        .on_hover_text("As wide as the picture, up to the size set in Settings")
        .clicked()
    {
        pick = Some(None);
    }
    resize(embed, text, pick?)
}

/// Where a picture can be. The choice made.
fn side_choices(ui: &mut Ui, embed: &Embed, text: &str, short: bool) -> Option<Change> {
    let mut pick = None;
    for (side, name, long) in [
        (None, "Own line", "On its own line"),
        (Some(Side::Left), "Left", "Left, with text beside it"),
        (Some(Side::Right), "Right", "Right, with text beside it"),
    ] {
        let choice = ui.selectable_label(embed.shown.side == side, if short { name } else { long });
        if (if short { choice.on_hover_text(long) } else { choice }).clicked() {
            pick = Some(side);
        }
    }
    put_beside(embed, text, pick?)
}

/// A small bar under a selected picture: where it is and how large.
pub fn bar(ui: &Ui, id: Id, tile: Rect, embed: &Embed, text: &str, pics: &mut Pictures<'_>) {
    let clip = ui.clip_rect();
    if embed.file.is_none() || pics.cache.held.is_some() || tile.bottom() < clip.top() || tile.bottom() + 8.0 > clip.bottom() {
        return;
    }
    let (pivot, at) = match pics.look.side(embed) {
        Some(Side::Right) => (egui::Align2::RIGHT_TOP, tile.right_bottom()),
        _ => (egui::Align2::LEFT_TOP, tile.left_bottom()),
    };
    let area = egui::Area::new(id).order(egui::Order::Middle).pivot(pivot).fixed_pos(at + vec2(0.0, 8.0));
    let change = area.show(ui.ctx(), |ui| {
        let frame = egui::Frame::popup(ui.style()).inner_margin(egui::Margin::symmetric(6, 3));
        frame.show(ui, |ui| {
            ui.horizontal(|ui| {
                let beside = if pics.look.beside { side_choices(ui, embed, text, true) } else { None };
                if pics.look.beside {
                    ui.separator();
                }
                beside.or(size_choices(ui, embed, text, true))
            })
            .inner
        })
        .inner
    });
    pics.out.extend(change.inner.map(Request::Change));
}

fn picture_menu(ui: &mut Ui, embed: &Embed, text: &str, file: &Path, pics: &mut Pictures<'_>) {
    ui.set_min_width(200.0);
    if pics.is_drawing(file) && ui.button("Edit drawing").on_hover_text("Or double-click it").clicked() {
        pics.out.push(Request::EditDrawing(embed.relink(text), file.to_path_buf()));
    }
    if ui.button("Open").clicked() {
        pics.out.push(Request::Open(file.to_path_buf()));
    }
    if ui.button(reveal_label(ui.ctx())).clicked() {
        pics.out.push(Request::Reveal(file.to_path_buf()));
    }
    if ui.button("Copy file path").clicked() {
        ui.ctx().copy_text(file.display().to_string());
    }
    ui.separator();
    pics.out.extend(size_choices(ui, embed, text, false).map(Request::Change));
    ui.separator();
    if pics.look.beside && !embed.cell {
        pics.out.extend(side_choices(ui, embed, text, false).map(Request::Change));
        ui.separator();
    }
    if !file.starts_with(pics.root) {
        let keep = ui.button("Keep a copy with the note");
        if keep.on_hover_text("Copy the file next to the note, so the note no longer depends on where it is now").clicked() {
            pics.out.push(Request::CopyIn(embed.relink(text), file.to_path_buf()));
        }
    }
    remove_button(ui, embed, text, pics);
}

fn remove_button(ui: &mut Ui, embed: &Embed, text: &str, pics: &mut Pictures<'_>) {
    let remove = ui.button(RichText::new("Remove from note").color(ui.visuals().error_fg_color));
    if remove.on_hover_text("The image file itself is kept").clicked() {
        if let Some(change) = removal(embed, text) {
            pics.out.push(Request::Change(change));
        }
    }
}

// Each argument is a different part of what the card shows.
#[allow(clippy::too_many_arguments)]
fn card(ui: &mut Ui, rect: Rect, id: Id, embed: &Embed, text: &str, file: &Path, tile: &Tile, pics: &mut Pictures<'_>) {
    let visuals = ui.visuals();
    let (fill, border, weak) = (visuals.faint_bg_color, visuals.widgets.noninteractive.bg_stroke.color, visuals.weak_text_color());
    ui.painter().rect(rect, 6.0, fill, Stroke::new(1.0, border), StrokeKind::Inside);
    // Under the buttons, so they keep their clicks.
    let background = ui.interact(rect, id, Sense::click());
    let missing = *tile == Tile::Missing;
    background.context_menu(|ui| {
        if !missing {
            if ui.button("Open").clicked() {
                pics.out.push(Request::Open(file.to_path_buf()));
            }
            if ui.button(reveal_label(ui.ctx())).clicked() {
                pics.out.push(Request::Reveal(file.to_path_buf()));
            }
            ui.separator();
        }
        remove_button(ui, embed, text, pics);
    });
    let icon_color = if missing { pics.warn } else { weak };
    icons::paint_sized(ui.painter(), pos2(rect.left() + 22.0, rect.top() + 24.0), Icon::Image, icon_color, 18.0);
    let inner = Rect::from_min_max(pos2(rect.left() + 42.0, rect.top() + 9.0), rect.max - vec2(10.0, 6.0));
    if inner.width() < 40.0 {
        return;
    }
    let mut ui = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)).id_salt(id));
    // Controls of the app's own size, which the card's is made for.
    ui.reset_style();
    ui.set_clip_rect(inner.intersect(ui.clip_rect()));
    ui.spacing_mut().item_spacing.y = 3.0;
    let (title, detail) = match tile {
        Tile::Missing => ("Image not found".to_owned(), shown_path(file, pics.root)),
        Tile::Unsupported => (
            "Can't preview this image".to_owned(),
            format!("{} \u{2014} Magnetite shows {}", file_name(file), attach::SHOWN_FORMATS),
        ),
        Tile::Broken(why) => ("Can't show this image".to_owned(), format!("{} \u{2014} {why}", file_name(file))),
        Tile::Picture(_) | Tile::Loading => return,
    };
    ui.add(Label::new(RichText::new(title).strong()).truncate());
    ui.add(Label::new(RichText::new(detail).small().color(weak)).truncate()).on_hover_text(file.display().to_string());
    ui.add_space(2.0);
    if missing {
        missing_actions(&mut ui, embed, text, file, pics);
        return;
    }
    ui.horizontal(|ui| {
        if ui.small_button("Open").clicked() {
            pics.out.push(Request::Open(file.to_path_buf()));
        }
        if ui.small_button(reveal_label(ui.ctx())).clicked() {
            pics.out.push(Request::Reveal(file.to_path_buf()));
        }
    });
}

/// Find the file again: search where it likely is, or choose it.
fn missing_actions(ui: &mut Ui, embed: &Embed, text: &str, file: &Path, pics: &mut Pictures<'_>) {
    let found = pics.cache.found(file).cloned();
    let searching = found.as_ref().is_some_and(|f| f.searching);
    ui.horizontal(|ui| {
        if searching {
            ui.label(RichText::new("Searching\u{2026}").small().color(ui.visuals().weak_text_color()));
        } else {
            let label = if found.is_some() { "Search again" } else { "Find it" };
            let tip = "Look for a file with this name in your notes, then in Downloads, Desktop, Pictures and Documents";
            if ui.small_button(label).on_hover_text(tip).clicked() {
                pics.cache.forget_found(file);
                pics.cache.find(ui.ctx(), file, pics.root);
            }
        }
        if ui.small_button("Choose file\u{2026}").clicked() {
            pics.out.push(Request::Locate(embed.relink(text)));
        }
    });
    let Some(found) = found.filter(|f| !f.searching) else { return };
    let weak = ui.visuals().weak_text_color();
    if found.candidates.is_empty() {
        let message = format!("No file named \u{201c}{}\u{201d} was found", file_name(file));
        ui.add(Label::new(RichText::new(message).small().color(weak)).truncate());
        return;
    }
    for candidate in found.candidates.iter().take(MAX_CANDIDATES) {
        ui.horizontal(|ui| {
            if ui.small_button("Use").on_hover_text(candidate.display().to_string()).clicked() {
                pics.out.push(Request::Use(embed.relink(text), candidate.clone()));
            }
            ui.add(Label::new(RichText::new(shown_path(candidate, pics.root)).small()).truncate());
        });
    }
}

/// Draw one line's images in the reading view, left to right, wrapping.
pub fn row(ui: &mut Ui, embeds: &[Embed], text: &str, pics: &mut Pictures<'_>) {
    let column = ui.available_width().max(1.0);
    let ctx = ui.ctx().clone();
    let mut shown = Vec::with_capacity(embeds.len());
    for e in embeds {
        let Some(file) = e.file.as_deref() else { continue };
        let t = tile(pics.cache, &ctx, file, pics.root);
        shown.push((e, tile_size(&t, e, column, &pics.look, pics.cache)));
    }
    if shown.is_empty() {
        return;
    }
    let sizes: Vec<Vec2> = shown.iter().map(|s| s.1).collect();
    let (offsets, height) = flow(&sizes, column);
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(vec2(column, height), Sense::hover());
    // Off screen: the room is kept, nothing is decoded.
    if ui.is_rect_visible(rect) {
        for ((e, size), off) in shown.iter().zip(offsets) {
            draw(ui, Rect::from_min_size(rect.min + off, *size), e, text, pics);
        }
    }
    ui.add_space(4.0);
}

/// The hover preview of an image named by a link.
pub fn preview(ui: &mut Ui, embed: &Embed, pics: &mut Pictures<'_>) {
    let Some(file) = embed.file.as_deref() else {
        ui.label("Web images aren't loaded");
        return;
    };
    let look = Look { width_pct: 100, max_height: pics.look.max_height.min(PREVIEW_H), zoom: 1.0, ..pics.look };
    let weak = ui.visuals().weak_text_color();
    match tile(pics.cache, ui.ctx(), file, pics.root) {
        Tile::Picture(px) => {
            let size = picture_size(px, None, PREVIEW_W, &look);
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let ppp = ui.ctx().pixels_per_point();
            let fit = [(size.x * ppp).ceil() as u32, (size.y * ppp).ceil() as u32];
            match pics.cache.texture(ui.ctx(), file, fit) {
                Some(texture) => egui::Image::from_texture(egui::load::SizedTexture::new(texture.id(), size)).corner_radius(3).paint_at(ui, rect),
                None => {
                    ui.painter().rect_filled(rect, 3.0, ui.visuals().faint_bg_color);
                }
            }
        }
        Tile::Loading => {
            ui.label(RichText::new("Loading\u{2026}").color(weak));
        }
        Tile::Missing => {
            ui.label(format!("Image not found: {}", shown_path(file, pics.root)));
        }
        Tile::Unsupported => {
            ui.label(format!("Magnetite can't preview this kind of image ({})", file_name(file)));
        }
        Tile::Broken(why) => {
            ui.label(why);
        }
    }
}

/// The character under `p` (relative to the galley), only over a glyph.
pub fn char_under(galley: &Galley, p: egui::Pos2) -> Option<usize> {
    let mut start = 0;
    for row in &galley.rows {
        if row.rect().contains(p) {
            let x = p.x - row.pos.x;
            return row.glyphs.iter().position(|g| (g.pos.x..g.max_x()).contains(&x)).map(|i| start + i);
        }
        start += row.char_count_including_newline().0;
    }
    None
}

/// Shown over the note while files are dragged over the window: where they
/// will land, at the caret.
pub fn drop_overlay(ui: &Ui, area: Rect, caret: Option<Rect>, accent: Color32) {
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::new("note-image-drop")));
    painter.rect_filled(area, 8.0, accent.gamma_multiply(0.07));
    painter.rect_stroke(area.shrink(3.0), 8.0, Stroke::new(2.0, accent.gamma_multiply(0.8)), StrokeKind::Inside);
    if let Some(c) = caret.filter(|c| area.contains(c.center())) {
        painter.line_segment([c.left_top(), c.left_bottom()], Stroke::new(2.5, accent));
        painter.circle_filled(c.left_top(), 3.5, accent);
    }
    let visuals = ui.visuals();
    let font = egui::TextStyle::Body.resolve(ui.style());
    let galley = painter.layout_no_wrap("Drop images to add them at the caret".to_owned(), font, visuals.strong_text_color());
    let label = Rect::from_center_size(pos2(area.center().x, area.bottom() - 34.0), galley.size() + vec2(28.0, 14.0));
    painter.rect(label, 8.0, visuals.window_fill, Stroke::new(1.0, accent), StrokeKind::Inside);
    painter.galley(label.center() - galley.size() / 2.0, galley, visuals.strong_text_color());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(pct: u8, max_height: f32) -> Look {
        Look { display: ImageDisplay::Inline, width_pct: pct, max_height, zoom: 1.0, beside: true, mouse: true }
    }

    #[test]
    fn pictures_fit_the_column_the_setting_and_the_height_limit() {
        // Small pictures keep their size; wide ones fit the column share.
        assert_eq!(picture_size([200, 100], None, 600.0, &look(100, 480.0)), vec2(200.0, 100.0));
        assert_eq!(picture_size([1200, 600], None, 600.0, &look(50, 480.0)), vec2(300.0, 150.0));
        // Tall ones stop at the height limit, keeping proportions.
        assert_eq!(picture_size([400, 1600], None, 600.0, &look(100, 400.0)), vec2(100.0, 400.0));
        // A width in the note wins over the setting, within the column.
        assert_eq!(picture_size([1200, 600], Some(500.0), 600.0, &look(25, 2000.0)), vec2(500.0, 250.0));
        assert_eq!(picture_size([100, 100], Some(900.0), 600.0, &look(25, 2000.0)), vec2(600.0, 600.0));
        // Degenerate sizes never divide by zero.
        assert_eq!(picture_size([0, 0], None, 600.0, &look(100, 480.0)), vec2(1.0, 1.0));
        // Zoom scales them all, up to the column (which it scales too).
        let zoomed = |max_height| Look { zoom: 2.0, ..look(100, max_height) };
        assert_eq!(picture_size([200, 100], None, 1200.0, &zoomed(480.0)), vec2(400.0, 200.0));
        assert_eq!(picture_size([200, 100], Some(250.0), 1200.0, &zoomed(480.0)), vec2(500.0, 250.0));
        assert_eq!(picture_size([400, 1600], None, 1200.0, &zoomed(400.0)), vec2(200.0, 800.0));
        assert_eq!(picture_size([1200, 600], None, 700.0, &zoomed(480.0)), vec2(700.0, 350.0));
    }

    #[test]
    fn tiles_flow_left_to_right_and_wrap() {
        let (offsets, height) = flow(&[vec2(200.0, 100.0), vec2(200.0, 50.0), vec2(300.0, 80.0)], 500.0);
        assert_eq!(offsets, vec![vec2(0.0, 0.0), vec2(208.0, 0.0), vec2(0.0, 108.0)]);
        assert_eq!(height, 188.0);
        // A tile wider than the column still gets its own row.
        let (offsets, height) = flow(&[vec2(900.0, 10.0)], 500.0);
        assert_eq!((offsets, height), (vec![vec2(0.0, 0.0)], 10.0));
    }

    #[test]
    fn embeds_know_their_files_lines_and_characters() {
        let root = Path::new("/notes");
        let text = "é intro\n![a|300](Week 1.assets/a.png) and ![w](https://x.test/w.png)\n`![c](c.png)`\n";
        let e = embeds(text, root, "CS/Week 1.md");
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].file.as_deref(), Some(Path::new("/notes/CS/Week 1.assets/a.png")));
        assert_eq!(e[0].shown, Shown { side: None, width: Some(300.0) });
        assert_eq!(e[0].line, 1);
        assert_eq!(e[0].chars, 8..37);
        assert_eq!(&text[e[0].markup.clone()], "![a|300](Week 1.assets/a.png)");
        assert_eq!(e[1].file, None);
        assert_eq!(embed_at_char(&e, 8).map(|e| e.line), Some(1));
        assert_eq!(embed_at_char(&e, 37), None);
        // The reading view finds the same embed from the slices it is given.
        let alt = &text[e[0].alt.clone()];
        let dest = &text[e[0].dest.clone()];
        let again = embed_in(text, alt, dest, root, "CS/Week 1.md").unwrap();
        assert_eq!((again.markup, again.file), (e[0].markup.clone(), e[0].file.clone()));
        assert_eq!(embed_in(text, "a|300", dest, root, "CS/Week 1.md"), None);
    }

    #[test]
    fn a_picture_moves_between_lines_and_sides() {
        let root = Path::new("/n");
        let go = |text: &str, to: usize, side: Option<Side>| {
            let e = &embeds(text, root, "N.md")[0];
            moved(e, text, to, side).map(|(edits, at)| {
                let new = links::apply(text, &edits);
                let e = embeds(&new, root, "N.md");
                assert_eq!(e.len(), 1, "{new}");
                assert_eq!(e[0].markup.start, at, "{new}");
                assert_eq!(e[0].shown.side, side);
                new
            })
        };
        let left = Some(Side::Left);
        // Down, up, to the start and to the end, with or without a last break.
        assert_eq!(go("a\n![p](p.png)\nb\nc\n", 16, None).unwrap(), "a\nb\n![p](p.png)\nc\n");
        assert_eq!(go("a\nb\n![p](p.png)\nc", 2, left).unwrap(), "a\n![p|left](p.png)\nb\nc");
        assert_eq!(go("a\n![p|300](p.png)", 0, left).unwrap(), "![p|left|300](p.png)\na");
        assert_eq!(go("![p](p.png)\na", 13, None).unwrap(), "a\n![p](p.png)");
        assert_eq!(go("![p](p.png)\na\n", 14, None).unwrap(), "a\n![p](p.png)\n");
        // Where it is: only its side changes, or nothing does.
        for to in [2, 14] {
            assert_eq!(go("a\n![p](p.png)\nb", to, left).unwrap(), "a\n![p|left](p.png)\nb");
            assert_eq!(go("a\n![p](p.png)\nb", to, None), None);
        }
        // From inside a line or a table cell to a line of its own.
        assert_eq!(go("x ![p](p.png) y\nb", 16, None).unwrap(), "x  y\n![p](p.png)\nb");
        assert_eq!(go("x ![p](p.png) y\nb", 0, None).unwrap(), "![p](p.png)\nx  y\nb");
        assert_eq!(go("a\n| ![p\\|300](p.png) |\n", 0, left).unwrap(), "![p|left|300](p.png)\na\n|  |\n");
        // Windows line breaks.
        assert_eq!(go("a\r\n![p](p.png)\r\nb\r\n", 19, None).unwrap(), "a\r\nb\r\n![p](p.png)\r\n");
        assert_eq!(go("a\r\nb\r\n![p](p.png)", 3, None).unwrap(), "a\r\n![p](p.png)\r\nb");
        // Typed in meanwhile: nothing moves.
        let e = &embeds("a\n![p](p.png)\nb", root, "N.md")[0];
        for text in ["é\n![p](p.png)\nb", "a", "", "aa\n![p](p.png)\nb"] {
            assert!(moved(e, text, 0, None).is_none());
        }
        assert!(moved(e, "a\n![p](p.png)\nb", 1, None).is_none(), "not between lines");
        // It joins no table or quote, and makes no line a heading.
        assert_eq!(go("![p](p.png)\n> q\nb", 16, None).unwrap(), "> q\n\n![p](p.png)\nb");
        assert_eq!(go("![p](p.png)\n| q |", 17, None).unwrap(), "| q |\n\n![p](p.png)");
        assert_eq!(go("a\n\n---\n![p](p.png)", 3, None).unwrap(), "a\n\n![p](p.png)\n\n---");
    }

    #[test]
    fn edits_resize_remove_insert_and_relink() {
        let root = Path::new("/n");
        let text = "Intro\n![a](a.png)\nText ![b](b.png) after\n";
        let e = embeds(text, root, "N.md");
        let apply = |c: &Change| {
            assert!(c.applies_to(text));
            links::apply(text, &[c.as_edit()])
        };
        assert_eq!(apply(&resize(&e[0], text, Some(480.0)).unwrap()), "Intro\n![a|480](a.png)\nText ![b](b.png) after\n");
        assert_eq!(resize(&e[0], text, None), None);
        // Alone on its line: the line goes. Among text: only the markup.
        assert_eq!(apply(&removal(&e[0], text).unwrap()), "Intro\nText ![b](b.png) after\n");
        assert_eq!(apply(&removal(&e[1], text).unwrap()), "Intro\n![a](a.png)\nText  after\n");
        let last = "x\n![z](z.png)";
        assert_eq!(links::apply(last, &[removal(&embeds(last, root, "N.md")[0], last).unwrap().as_edit()]), "x");
        // Inserted on a line of its own, the caret on the next line.
        let (c, caret) = insertion("ab", 1, "![i](i.png)");
        assert_eq!((links::apply("ab", &[c.as_edit()]), caret), ("a\n![i](i.png)\nb".to_owned(), 14));
        let (c, caret) = insertion("line\n", 5, "![i](i.png)");
        assert_eq!((links::apply("line\n", &[c.as_edit()]), caret), ("line\n![i](i.png)\n".to_owned(), 17));
        let (c, caret) = insertion("a\nb", 1, "![i](i.png)");
        assert_eq!((links::apply("a\nb", &[c.as_edit()]), caret), ("a\n![i](i.png)\nb".to_owned(), 14));
        // On the blank line between paragraphs: it stays, below the picture,
        // and the caret with it, so the next picture keeps it too.
        let (c, caret) = insertion("a\n\nb", 2, "![i](i.png)");
        assert_eq!((links::apply("a\n\nb", &[c.as_edit()]), caret), ("a\n![i](i.png)\n\nb".to_owned(), 14));
        let (c, caret) = insertion("\nb", 0, "![i](i.png)");
        assert_eq!((links::apply("\nb", &[c.as_edit()]), caret), ("![i](i.png)\n\nb".to_owned(), 12));
        // A note with Windows line breaks gets them in the line it gains.
        let crlf = "a\r\n\r\nb";
        let (c, caret) = insertion(crlf, 3, "![i](i.png)");
        assert_eq!((links::apply(crlf, &[c.as_edit()]), caret), ("a\r\n![i](i.png)\r\n\r\nb".to_owned(), 16));
        let (c, caret) = insertion(crlf, 1, "![i](i.png)");
        assert_eq!((links::apply(crlf, &[c.as_edit()]), caret), ("a\r\n![i](i.png)\r\n\r\nb".to_owned(), 16));
        let (c, caret) = insertion("a\r\nb", 4, "![i](i.png)");
        assert_eq!((links::apply("a\r\nb", &[c.as_edit()]), caret), ("a\r\nb\r\n![i](i.png)\r\n".to_owned(), 19));
        // Without a mark, a relink finds the image by what it said, nearest where it was.
        let twice = "![a](gone.png)\n![b](gone.png)\n";
        let r = Relink { dest: "gone.png".into(), near: 15, mark: None };
        let c = relink_change(twice, &r, None, "<found it.png>").unwrap();
        assert_eq!(links::apply(twice, &[c.as_edit()]), "![a](gone.png)\n![b](<found it.png>)\n");
        assert_eq!(relink_change(twice, &Relink { dest: "other.png".into(), near: 0, mark: None }, None, "x.png"), None);
        assert_eq!(relink_span(twice, &r), Some(20..28));
        // With its link followed, only the image whose link is there.
        let c = relink_change(twice, &r, Some(5..13), "x.png").unwrap();
        assert_eq!(links::apply(twice, &[c.as_edit()]), "![a](x.png)\n![b](gone.png)\n");
        assert_eq!(relink_change(twice, &r, Some(3..13), "x.png"), None);
    }

    #[test]
    fn gaps_open_below_image_lines_and_move_the_rows_after() {
        let ctx = egui::Context::default();
        let mut base = None;
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let job = egui::text::LayoutJob::simple("one\n![a](a.png)\nthree".to_owned(), egui::FontId::proportional(14.0), Color32::WHITE, 300.0);
            base = Some(ui.fonts_mut(|f| f.layout_job(job)));
        });
        let base = base.unwrap();
        let rows: Vec<f32> = base.rows.iter().map(|r| r.pos.y).collect();
        let (galley, placed) = open_gaps(&base, &[(1, 0, vec2(100.0, 50.0))], 300.0);
        let gap = PAD_TOP + 50.0 + PAD_BOTTOM;
        assert_eq!(galley.rows[0].pos.y, rows[0]);
        assert_eq!(galley.rows[1].pos.y, rows[1]);
        assert_eq!(galley.rows[2].pos.y, rows[2] + gap);
        assert_eq!(galley.rect.height(), base.rect.height() + gap);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].rect.top(), base.rows[1].rect().bottom() + PAD_TOP);
        // Clicking below the image still lands on the line after it.
        let below = galley.rows[2].rect().center();
        assert!(galley.cursor_from_pos(below.to_vec2()).index.0 >= 16);
        // No images: the very same galley.
        let (same, none) = open_gaps(&base, &[], 300.0);
        assert!(Arc::ptr_eq(&same, &base) && none.is_empty());
    }
}

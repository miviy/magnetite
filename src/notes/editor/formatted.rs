//! Formatted editing: the note is shown as it reads and edited in place.
//!
//! Only the part holding the caret (a line, a table cell or a code block) is
//! a live `TextEdit`; everything else is painted from cached layouts. Typing
//! changes the field's visible text, and each change is written back to the
//! Markdown through [`rich`], which keeps the user's own source wherever it
//! can. The Markdown stays the only copy of the note, so switching to source
//! editing never converts anything.
//!
//! Keys that cross a field's edge (Enter, Backspace at the start, arrows at
//! the first or last row, Tab in a table) and commands (undo, copy, paste,
//! formatting) are handled here, one per frame and only when nothing typed
//! earlier in the frame is still waiting: the rest of the frame's input then
//! waits for the next frame, the same ordering source editing uses.
use std::{
    borrow::Cow,
    collections::HashMap,
    hash::{Hash, Hasher},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use eframe::egui::{
    self,
    emath::Rangef,
    text::{CCursor, CCursorRange, LayoutJob},
    vec2, Align, Color32, CursorIcon, Event, EventFilter, FontId, Galley, Id, Key, Layout, Modifiers, Pos2, Rect,
    Sense, Stroke, StrokeKind, TextEdit, TextFormat, UiBuilder, Vec2,
};

mod equations;
mod selection;
mod vim;

use selection::Room;

use super::{
    has_room,
    history::{self, EditKind, History, Join, Selection},
    language::{Picked, Picker},
    line_endings, mark_image_request, may_change_text_or_selection, put_cursors, restyling,
    suggest::{self, Links},
    toolbar::{self, Action},
    EditorOutput, EditorState, Painter,
};
use crate::clipboard::{self, Pastes};
use crate::customize::Tool;
use crate::icons::{self, Icon};
use crate::model::{ImageDisplay, NoteLook, Settings};
use crate::notes::{
    bullets::Bullet,
    code,
    images::{
        links::{self, Edit, Side},
        marks::Marks,
        view::{self, Embed, Grip, Hands, Held as InHand, Pictures, Request},
        wrap::{Beside, Floats},
    },
    lines::{self, Case},
    math,
    markdown::{
        self, aligned, aligned_at, commands, from_html,
        rich::{
            self, insert,
            look::{self, Restyle, Target},
            typing_attr, Attr, Back, Caret, Content, Doc, FieldKey, FieldKind, Kind, LineStyle, Link, Span, Spot, TableOp,
        },
        Block, List, Paint, Style,
    },
    paper,
    store::OpenNote,
    syntax::{self, Language},
};
use crate::shortcuts::{Action as Shortcut, Active, Chord, Keymap, Scope};
use crate::spell;
use crate::textbox::TextBox;

/// Narrowest a field is ever laid out.
const MIN_WRAP: f32 = 24.0;
/// Padding inside a table cell.
const CELL_PAD: Vec2 = vec2(8.0, 5.0);
/// Bytes of text whose layouts are kept though nothing shows them.
const STALE_BYTES: usize = 64 * 1024;
/// Room under a table for its add-row / add-column buttons.
const TABLE_STRIP: f32 = 22.0;
/// A picture moved up or down less than this stays at its line.
const STILL: f32 = 12.0;
/// The space above the first line.
const PAGE_TOP: f32 = 14.0;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// What holds the caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    /// A line, table cell or code block.
    Field(FieldKey),
    /// A picture or divider, selected as a whole.
    Block(usize),
    /// Several fields (lines, cells, whole pictures and dividers) selected.
    /// No field is live then: see [`selection`].
    Span(Span),
}

impl Default for Focus {
    fn default() -> Self {
        Focus::Field(FieldKey::body(0))
    }
}

/// The caret: what holds it and, in a field, the selected characters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Sel {
    focus: Focus,
    range: Range<usize>,
    /// The caret is at the start of `range`: it was selected backwards.
    back: bool,
}

impl Sel {
    fn field(key: FieldKey, range: Range<usize>) -> Self {
        Sel { focus: Focus::Field(key), range, back: false }
    }

    fn caret(key: FieldKey, at: usize) -> Self {
        Self::field(key, at..at)
    }

    fn block(block: usize) -> Self {
        Sel { focus: Focus::Block(block), range: 0..0, back: false }
    }
}

impl Selection for Sel {
    fn same_field(&self, other: &Self) -> bool {
        self.focus == other.focus
    }
}

/// A style chosen for what is typed next. It holds while typing goes on,
/// also over a space Markdown can't style before a word follows it, until
/// the caret goes somewhere else.
#[derive(Clone, Debug)]
struct Next {
    /// Bold and the like. A link goes on by itself in the middle of one.
    marks: u8,
    /// Turned on by hand, rather than what typing goes on in.
    chosen: bool,
    /// Where in the field it starts. Spaces typed since then take it
    /// together with the word after them.
    from: usize,
    /// It follows other text, which ended here: deleting back into that ends
    /// it.
    after: Option<usize>,
    /// Deleting went back into a word with styles it doesn't have, such as
    /// one Markdown was typed around: the word goes on in those.
    back: bool,
    /// Marks ended that style in this text ([`Formatted::version`]) that may
    /// be part of a name or web address.
    name: Option<Name>,
}

/// A letter, a digit or one of `more` typed at `at`, right after the marks,
/// shows they are part of a name (`_foo_bar`) or a web address.
#[derive(Clone, Debug)]
struct Name {
    /// The text's version and the caret.
    at: (u64, usize),
    more: &'static str,
    /// [`Next::after`] as it was before them.
    after: Option<usize>,
    /// Punctuation typed since, which an address may go on after.
    since: Option<char>,
    /// The note before they did, where undo would take back more.
    was: Option<Was>,
}

/// An earlier text of the note, as what differs from the one it has.
#[derive(Clone, Debug)]
struct Was {
    /// The bytes that were `text`.
    at: Range<usize>,
    text: String,
    /// Where the caret was in the field.
    caret: usize,
}

impl Was {
    fn new(old: &str, now: &str, caret: usize) -> Self {
        let (at, new, text) = history::splice(now, old);
        Was { at: at..at + new.len(), text, caret }
    }

    fn in_place_of(&self, now: &str) -> String {
        [&now[..self.at.start], &self.text, &now[self.at.end..]].concat()
    }
}

impl Name {
    /// Whether `c` shows it.
    fn has(&self, c: char) -> bool {
        c.is_alphanumeric() || self.more.contains(c)
    }
}

impl Next {
    fn new(marks: u8, from: usize, chosen: bool) -> Self {
        Next { marks, chosen, from, after: Some(from), back: false, name: None }
    }
}

/// The text ([`Formatted::version`]), the selection and the style typed next
/// that the toolbar shows the styles of.
type OnFor = (u64, Sel, Option<u8>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Scroll {
    #[default]
    None,
    /// Bring the caret into view.
    Reveal,
    /// Do that only when nothing of the selection is on screen: a change to
    /// all of it leaves the page where it is.
    Selection,
    /// Centre it (jumps from the outline, search and find).
    Center,
}

#[derive(Default)]
pub(crate) struct Formatted {
    doc: Doc,
    /// Bumped every time `doc` is parsed again.
    version: u64,
    /// `doc` is to be parsed again though the text is the same.
    stale: bool,
    sel: Sel,
    /// The focused field's visible text and styles, as last written.
    content: Content,
    /// The focused field's text as the `TextEdit` edits it.
    buf: String,
    /// Styles for the next typed characters (bold pressed with no selection).
    pending: Option<Next>,
    /// The spaces after a heading's, item's or cell's first word when that
    /// word was just deleted. Markdown can't keep them in front, so they come
    /// back with the word typed next.
    lead: Option<String>,
    /// The text ([`Self::version`]) in which a letter typed last put marks
    /// back, and how many characters were typed between them and it.
    named: Option<(u64, usize)>,
    /// What the toolbar shows as on, and for what.
    on: Option<(OnFor, toolbar::On)>,
    history: History<Sel>,
    deferred: Vec<Event>,
    layouts: Layouts,
    geo: Vec<Geo>,
    /// The version of the note `geo` shows.
    laid: u64,
    total: f32,
    /// What of the page is in view, from the column's top-left.
    view: Option<Rect>,
    /// The note's images, found again when the text, the note or the notes
    /// folder changes, and what they were found for.
    embeds: Vec<Embed>,
    embeds_for: Option<(u64, Rc<str>, PathBuf)>,
    /// What clicks on pictures asked the rest of the app for (open a file,
    /// find a missing one).
    requests: Vec<Request>,
    link: Option<LinkEdit>,
    equation: Option<equations::Editing>,
    /// The open list of languages, and the version of `doc` it is for.
    languages: Option<(Picker, u64)>,
    /// How far each code block, in note order, is scrolled sideways.
    code_x: Vec<f32>,
    /// Horizontal position kept while moving up and down between blocks.
    goal_x: Option<f32>,
    want_focus: bool,
    /// Where the held mouse button was pressed, to select from there.
    drag: Option<Spot>,
    /// The text ([`Self::version`]) without the lines an input method's
    /// unfinished text is to replace: they come back if it is given up.
    replacing: Option<u64>,
    /// Changes made to several lines at once in this frame, line by line,
    /// each with the text it changed. Kept only while `follows`.
    changes: Vec<(String, Vec<Edit>)>,
    /// Something waits at a place in the note (a picture being copied).
    follows: bool,
    /// It was let go of this frame.
    released: bool,
    /// Write `sel.range` into the `TextEdit`'s state before it is shown.
    push_cursor: bool,
    scroll: Scroll,
    /// One of the editor's parts has keyboard focus this frame.
    active: bool,
    /// The focused field's layout and screen position this frame.
    galley: Option<(FieldKey, Arc<Galley>, Pos2)>,
    /// The misspelled word right-clicked in a table cell, whose menu
    /// starts with its suggestions.
    cell_spell: Option<(FieldKey, spell::Hit)>,
    reported: Option<(u64, Sel)>,
    /// The column's top-left on screen this frame.
    origin: Pos2,
    /// Notebook paper rules collected while painting, when the paper is on.
    rules: Option<paper::Lines>,
    /// The focused field's text was written this frame (for link suggestions).
    typed: bool,
    /// The field the link suggestions were last following.
    links_field: Option<FieldKey>,
    /// The open note's path, for working out where its links lead.
    rel: Rc<str>,
}

/// Everything a frame's edits need besides the editor's own state.
struct Cx<'a> {
    ctx: egui::Context,
    note: &'a mut OpenNote,
    settings: &'a Settings,
    output: &'a mut EditorOutput,
    base: Id,
    now: f64,
    /// An input method is composing text in the focused field.
    composing: bool,
    /// How to draw the caret (`None` leaves it to egui).
    caret: Option<crate::caret::Look>,
    pastes: &'a mut Pastes,
    painter: &'a mut Painter,
    marks: LinkMarks<'a>,
}

/// Where links lead, for drawing the ones that lead nowhere in red.
#[derive(Clone, Copy)]
struct LinkMarks<'a> {
    /// The link index generation (`None` without an index).
    gen: Option<u64>,
    /// Whether a link (with its visible text) leads to no note or heading.
    broken: &'a dyn Fn(&Link, &str) -> bool,
}

/// For each character, whether it belongs to a link that leads nowhere;
/// empty when the text has no links.
fn broken_chars(text: &str, attrs: &[Attr], broken: &dyn Fn(&Link, &str) -> bool) -> Vec<bool> {
    if !attrs.iter().any(|a| a.link.is_some()) {
        return Vec::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = vec![false; attrs.len()];
    let mut i = 0;
    while i < attrs.len() {
        let Some(link) = attrs[i].link.as_deref() else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        while j < attrs.len() && attrs[j].same_link(&attrs[i]) {
            j += 1;
        }
        if matches!(link, Link::Wiki(_) | Link::Url(_)) {
            let label: String = chars.get(i..j).unwrap_or_default().iter().collect();
            if broken(link, &label) {
                out[i..j].fill(true);
            }
        }
        i = j;
    }
    out
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// A field's misspelled words, as ranges of its visible characters.
type Misspelled = Rc<[Range<usize>]>;

/// Laid-out fields, kept while they are used so unchanged blocks are never
/// parsed or laid out again.
#[derive(Default)]
struct Layouts {
    /// The style, pixels per point and `theme::font_generation` laid out for.
    sig: Option<(Style, u32, u64)>,
    map: HashMap<u64, (Arc<Galley>, u32)>,
    /// Misspelled words (visible characters) of fields drawn without a
    /// caret, kept like their layouts.
    spelling: HashMap<u64, (Misspelled, u32)>,
    frame: u32,
    used: usize,
    /// Bytes of text laid out for this frame, and of all the layouts kept.
    used_bytes: usize,
    bytes: usize,
}

impl Layouts {
    fn begin(&mut self, sig: (Style, u32, u64)) {
        if self.sig != Some(sig) {
            self.map.clear();
            self.bytes = 0;
            self.sig = Some(sig);
        }
        self.frame = self.frame.wrapping_add(1);
        self.used = 0;
        self.used_bytes = 0;
    }

    fn get(&mut self, ui: &egui::Ui, key: u64, job: impl FnOnce() -> LayoutJob) -> Arc<Galley> {
        self.get_with(key, || ui.fonts_mut(|f| f.layout_job(job())))
    }

    fn get_with(&mut self, key: u64, lay_out: impl FnOnce() -> Arc<Galley>) -> Arc<Galley> {
        self.used += 1;
        if let Some((galley, used)) = self.map.get_mut(&key) {
            *used = self.frame;
            self.used_bytes += galley.text().len();
            return Arc::clone(galley);
        }
        let galley = lay_out();
        self.used_bytes += galley.text().len();
        self.put(key, Arc::clone(&galley));
        galley
    }

    /// Keep a layout made elsewhere: [`Self::get`] finds it under `key`.
    fn put(&mut self, key: u64, galley: Arc<Galley>) {
        self.bytes += galley.text().len();
        self.map.insert(key, (galley, self.frame));
    }

    fn end(&mut self) {
        let frame = self.frame;
        // Typing leaves the layout before each key behind. A layout takes a
        // hundred times the room of its text, so few of a long one are kept.
        if self.map.len() > self.used * 2 + 64 || self.bytes > self.used_bytes * 2 + STALE_BYTES {
            self.map.retain(|_, (_, used)| frame.wrapping_sub(*used) < 2);
            self.bytes = self.map.values().map(|(galley, _)| galley.text().len()).sum();
        }
        if self.spelling.len() > self.used * 2 + 64 {
            self.spelling.retain(|_, (_, used)| frame.wrapping_sub(*used) < 2);
        }
    }

    fn misspelled(&mut self, key: u64, find: impl FnOnce() -> Vec<Range<usize>>) -> Misspelled {
        if let Some((wrong, used)) = self.spelling.get_mut(&key) {
            *used = self.frame;
            return Rc::clone(wrong);
        }
        let wrong: Misspelled = find().into();
        self.spelling.insert(key, (Rc::clone(&wrong), self.frame));
        wrong
    }
}

fn hash_of(value: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// What a field's layout is kept under in [`Layouts`].
fn layout_id(source: &str, look: Look, wrap: f32, hits: &[(Range<usize>, bool)], links: Option<u64>) -> u64 {
    hash_of((source, look.strong, look.mono, look.language.map(|l| l.id), look.kind, look.align, wrap.to_bits(), hits, links))
}

/// How a field's text is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    kind: Block,
    /// Table header: bold.
    strong: bool,
    /// Code: monospace, in the colours of `language`.
    mono: bool,
    language: Option<&'static Language>,
    /// Where a table column's text is.
    align: Align,
}

/// A field's place in its block (relative to the column's top-left).
#[derive(Clone)]
struct FieldGeo {
    key: FieldKey,
    /// Where its text starts.
    text: Vec2,
    wrap: f32,
    galley: Arc<Galley>,
    look: Look,
    /// Where a click places the caret in it.
    hit: Rect,
    /// Find's matches in it (visible characters; whether each is the
    /// current one).
    hits: Vec<(Range<usize>, bool)>,
    /// What it is seen through when it may be wider: code.
    view: Option<Rect>,
    /// The pictures its rows go around.
    beside: Beside,
}

impl FieldGeo {
    /// Where its lines start, also when code is scrolled sideways.
    fn left(&self) -> f32 {
        self.view.map_or(self.text.x, |view| view.left())
    }
}

enum Marker {
    None,
    Bullet(Bullet),
    Number(Arc<Galley>),
    Check(bool),
}

enum Deco {
    Line { marker: Marker, indent: f32, marker_w: f32, quote: bool },
    /// Column and row edges; `blank`: what a cell a short row leaves out
    /// shows (it has no geometry of its own, see [`Geo::field`]); `pad`: the
    /// space around a cell's text.
    Table { cols: Vec<f32>, rows: Vec<f32>, blank: Arc<Galley>, pad: Vec2, aligns: Vec<Align> },
    Code(CodeDeco),
    Rule,
    /// A line of nothing but pictures.
    Pictures,
    /// An equation, and where it is in its block.
    Equation(Arc<Galley>, Vec2),
}

/// A code block's place in its block and what its bar says.
struct CodeDeco {
    frame: code::Frame,
    /// What stands after the fence; `None` for code shown as its source.
    info: Option<String>,
    /// Which of the note's code blocks this is, for `Formatted::code_x`.
    nth: usize,
    /// How far its code scrolls sideways.
    room: f32,
}

struct Geo {
    top: f32,
    height: f32,
    /// In key order. A table has only the cells its rows hold.
    fields: Vec<FieldGeo>,
    deco: Deco,
    /// The block's pictures, under its text or at the sides.
    tiles: Vec<Tile>,
}

impl Geo {
    /// All it draws, pictures that reach down beside the next blocks too
    /// (relative to the column's top-left).
    fn drawn(&self, width: f32) -> Rect {
        let own = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(width, self.height));
        self.tiles.iter().filter(|t| t.side.is_some()).fold(own, |all, t| all | t.rect).translate(vec2(0.0, self.top))
    }

    /// Its place as a whole: that of its pictures for a line of nothing but
    /// pictures at the sides, which takes no room itself.
    fn whole(&self, width: f32) -> Rect {
        match self.tiles.iter().map(|t| t.rect).reduce(|a, b| a | b) {
            Some(tiles) if self.height == 0.0 => tiles.translate(vec2(0.0, self.top)),
            _ => Rect::from_min_size(egui::pos2(0.0, self.top), vec2(width, self.height)),
        }
    }
}

impl Geo {
    /// A field's place: as laid out, or for a cell a short row leaves out,
    /// from the table's grid. A table with a long header and short rows
    /// stores and measures only the cells there are.
    fn field(&self, key: FieldKey) -> Option<Cow<'_, FieldGeo>> {
        if let Ok(i) = self.fields.binary_search_by_key(&key, |f| f.key) {
            return Some(Cow::Borrowed(&self.fields[i]));
        }
        let Deco::Table { cols, rows, blank, pad: cell_pad, aligns } = &self.deco else { return None };
        let (&left, &right) = (cols.get(key.col)?, cols.get(key.col + 1)?);
        let (&top, &bottom) = (rows.get(key.row)?, rows.get(key.row + 1)?);
        let (pad, wrap) = cell_inset(right - left, cell_pad.x);
        let look = cell_look(key.row, aligns.get(key.col).copied());
        Some(Cow::Owned(FieldGeo {
            key,
            text: vec2(left + pad, top + cell_pad.y),
            wrap,
            galley: aligned(Arc::clone(blank), look.align, wrap),
            look,
            hit: Rect::from_min_max(egui::pos2(left, top), egui::pos2(right, bottom)),
            hits: Vec::new(),
            view: None,
            beside: Beside::default(),
        }))
    }

    /// The fields to draw and give clicks to: a table's cells in `view`
    /// (relative to the block) and the caret's, every other block's all.
    fn fields_in(&self, block: usize, view: Rect, caret: Option<FieldKey>) -> Vec<Cow<'_, FieldGeo>> {
        let Deco::Table { cols, rows, .. } = &self.deco else { return self.fields.iter().map(Cow::Borrowed).collect() };
        let shown = |edges: &[f32], from: f32, to: f32| {
            let n = edges.len().saturating_sub(1);
            edges.get(1..).map_or(0, |e| e.partition_point(|&end| end <= from))..edges[..n].partition_point(|&start| start < to)
        };
        let (rs, cs) = (shown(rows, view.top(), view.bottom()), shown(cols, view.left(), view.right()));
        let mut out: Vec<_> = rs
            .flat_map(|row| cs.clone().map(move |col| FieldKey { block, row, col }))
            .filter_map(|key| self.field(key))
            .collect();
        if let Some(key) = caret.filter(|k| k.block == block && !out.iter().any(|f| f.key == *k)) {
            out.extend(self.field(key));
        }
        out
    }
}

/// A place in the text that stays where it is on screen while the note is
/// zoomed: in a block, a line of a field's text (by a character of it), and
/// how far down the line, or the block without one, it is (0 to 1; more past
/// the last block).
struct Held {
    block: usize,
    text: Option<(usize, CCursor)>,
    part: f32,
}

/// How a table cell's text sits in a column `width` wide: its padding
/// (`pad` where there is room) and wrap width. Text stays inside its column,
/// however narrow.
fn cell_inset(width: f32, pad: f32) -> (f32, f32) {
    let pad = pad.min(width * 0.15);
    (pad, (width - 2.0 * pad).max(1.0))
}

fn cell_look(row: usize, align: Option<Align>) -> Look {
    Look { kind: Block::Plain, strong: row == 0, mono: false, language: None, align: align.unwrap_or_default() }
}

/// A picture, or for an image shown as a link, its label (relative to the
/// column's left and the block's top).
struct Tile {
    /// Index in `Formatted::embeds`.
    embed: usize,
    rect: Rect,
    label: Option<Arc<Galley>>,
    /// The side it is at, with the text after it beside it.
    side: Option<Side>,
}

fn text_kind(s: LineStyle) -> Block {
    if s.heading > 0 {
        Block::Heading(s.heading)
    } else if s.list == Some(List::Task) && s.checked {
        Block::Item(List::Task, true)
    } else if s.list == Some(List::Quote) {
        Block::Item(List::Quote, false)
    } else {
        Block::Plain
    }
}

fn format_for(style: &Style, look: Look, attr: &Attr) -> TextFormat {
    if look.mono {
        return style.code.format();
    }
    let mut f = style.rich_format(look.kind, attr);
    if look.strong && !attr.has(rich::CODE) {
        f.font_id = crate::theme::strong(&f.font_id);
    }
    f
}

/// The layout job for a field of code, coloured by its language.
fn code_job(text: &str, look: Look, style: &Style, wrap: f32, hits: &[(Range<usize>, bool)]) -> LayoutJob {
    let bytes: Vec<Range<usize>> = hits.iter().map(|(r, _)| rich::byte_of(text, r.start)..rich::byte_of(text, r.end)).collect();
    let mut paint = Paint::new(text, &bytes, hits.iter().position(|(_, active)| *active), style);
    style.code.job(text, look.language, wrap, &mut paint)
}

/// The layout job for a field: `attrs` holds one style per character of
/// `text`; `hits` are find matches (visible ranges, the active one marked).
#[allow(clippy::too_many_arguments)]
fn field_job(
    text: &str,
    attrs: &[Attr],
    look: Look,
    style: &Style,
    wrap: f32,
    hits: &[(Range<usize>, bool)],
    broken: &dyn Fn(&Link, &str) -> bool,
    equations: &[(usize, TextFormat)],
) -> LayoutJob {
    let mut job = LayoutJob::default();
    // The width given: a narrow table column's is less than any line's.
    job.wrap.max_width = wrap.max(1.0);
    // A space typed at the end of a line must show, as in any text editor.
    job.keep_trailing_whitespace = true;
    let plain = Attr::default();
    if text.is_empty() {
        job.append("", 0.0, format_for(style, look, &plain));
        return job;
    }
    let hit_at = |i: usize| hits.iter().find(|(r, _)| r.contains(&i)).map(|(_, active)| *active);
    let bad = broken_chars(text, attrs, broken);
    let mut run_start = 0;
    // The styles, whether it is a match, whether its link is broken, and
    // which equation it is.
    type Run<'a> = (&'a Attr, Option<bool>, bool, Option<usize>);
    let mut run_key: Option<Run> = None;
    let push = |job: &mut LayoutJob, from: usize, to: usize, key: Run| {
        let mut f = match key.3.and_then(|n| equations.get(n)) {
            Some((_, f)) => f.clone(),
            None => format_for(style, look, key.0),
        };
        if key.2 {
            f.color = style.broken;
            f.underline = Stroke::new(1.0, style.broken);
        }
        if let Some(active) = key.1 {
            f.background = style.find;
            if active {
                f.underline = Stroke::new(2.0, style.text);
            }
        }
        job.append(&text[from..to], 0.0, f);
    };
    let mut next = 0;
    for (i, (b, _)) in text.char_indices().enumerate() {
        let equation = equations.get(next).filter(|(at, _)| *at == i).map(|_| next);
        next += usize::from(equation.is_some());
        let key = (attrs.get(i).unwrap_or(&plain), hit_at(i), bad.get(i).copied().unwrap_or(false), equation);
        if let Some(prev) = run_key.filter(|k| *k != key) {
            push(&mut job, run_start, b, prev);
            run_start = b;
        }
        if run_start == b || run_key.is_none() {
            run_key = Some(key);
        }
    }
    if let Some(key) = run_key {
        push(&mut job, run_start, text.len(), key);
    }
    job
}

/// A field's text laid out, with its equations drawn in it.
#[allow(clippy::too_many_arguments)]
fn field_text(
    ui: &egui::Ui,
    text: &str,
    attrs: &[Attr],
    look: Look,
    style: &Style,
    wrap: f32,
    hits: &[(Range<usize>, bool)],
    broken: &dyn Fn(&Link, &str) -> bool,
    beside: &Beside,
) -> Arc<Galley> {
    let room = beside.narrowest(wrap);
    ui.fonts_mut(|fonts| {
        let mut drawn = Vec::new();
        let mut formats = Vec::new();
        for (i, a) in attrs.iter().enumerate() {
            let Some(m) = &a.math else { continue };
            let like = format_for(style, look, a);
            let eq = math::Placeholder::new(fonts, &m.tex, m.display, style.math(&like), room);
            formats.push((i, eq.format(fonts, &like)));
            drawn.push((i, eq));
        }
        math::lay_out(fonts, field_job(text, attrs, look, style, wrap, hits, broken, &formats), &drawn, beside)
    })
}

/// Byte ranges of a field's text that spell checking reads: not code, a
/// picture's description, or a link that shows its own address or note name.
fn prose_of(text: &str, attrs: &[Attr]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (i, (b, c)) in text.char_indices().enumerate() {
        let prose = attrs.get(i).is_none_or(|a| {
            !a.has(rich::CODE) && a.math.is_none() && matches!(a.link.as_deref(), None | Some(Link::Url(_) | Link::Wiki(Some(_))))
        });
        if prose {
            match out.last_mut() {
                Some(last) if last.end == b => last.end = b + c.len_utf8(),
                _ => out.push(b..b + c.len_utf8()),
            }
        }
    }
    out
}

/// What text typed at `at` in a style chosen for it looks like.
fn styled(content: &Content, marks: u8, at: usize) -> Attr {
    Attr { marks, ..content.inherit(at) }
}

/// Styles for a buffer the `TextEdit` changed but that isn't written yet
/// (typing this frame, or an input method's provisional text).
fn provisional(content: &Content, text: &str, pending: Option<u8>) -> Vec<Attr> {
    let (range, insert) = diff(&content.text, text, None);
    let attr = pending.map_or_else(|| typing_attr(content, &range), |marks| styled(content, marks, range.start));
    let mut attrs = content.attr.clone();
    let range = range.start.min(attrs.len())..range.end.min(attrs.len());
    attrs.splice(range, std::iter::repeat_n(attr, insert.chars().count()));
    attrs
}

/// Whether `with` starts with a backslash that escapes what `without`
/// starts with.
fn escapes(with: &str, without: &str) -> bool {
    let next = without.chars().next().filter(|c| c.is_ascii_punctuation() && *c != '\\');
    next.is_some_and(|c| with.strip_prefix('\\').is_some_and(|rest| rest.starts_with(c)))
}

/// What changed in each line, or in all of the text when `new` has more
/// lines than `old` or fewer. A backslash put in or taken out is a change of
/// its own: a web address gets or loses one away from where its line was
/// edited.
fn line_edits(old: &str, new: &str) -> Vec<Edit> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    let pairs = if a.len() == b.len() { a.into_iter().zip(b).collect() } else { vec![(old, new)] };
    let mut edits = Vec::new();
    let mut at = 0;
    for (mut a, mut b) in pairs {
        while a != b {
            let (start, removed, text) = history::splice(a, b);
            (a, b, at) = (&a[start..], &b[start..], at + start);
            let (cut, text) = if escapes(a, b) {
                (1, String::new())
            } else if escapes(b, a) {
                (0, "\\".to_owned())
            } else {
                (removed.len(), text)
            };
            (a, b) = (&a[cut..], &b[text.len()..]);
            edits.push(Edit { range: at..at + cut, text });
            at += cut;
        }
        at += a.len() + 1;
    }
    edits
}

/// Visible characters `range` of `old` became `insert` in `new`. With a
/// caret hint, a run of equal characters is split where the caret says.
fn diff(old: &str, new: &str, caret: Option<usize>) -> (Range<usize>, String) {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let mut p = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let room = a.len().min(b.len()) - p;
    let s = a.iter().rev().zip(b.iter().rev()).take(room).take_while(|(x, y)| x == y).count();
    let removed = a.len() - p - s;
    let added = b.len() - p - s;
    if added == 0 && removed > 0 {
        // "a" from "aa": the caret tells which one is gone. Two equations
        // side by side are the same character.
        if let Some(c) = caret.filter(|&c| c < p) {
            if a[c + removed..] == b[c..] {
                p = c;
            }
        }
    }
    if removed == 0 && added > 0 {
        // "aa" from "a": the caret tells which one is new.
        if let Some(c) = caret.filter(|&c| c >= added && c - added < p) {
            let q = c - added;
            if a[..q] == b[..q] && a[q..] == b[c..] {
                p = q;
            }
        }
    }
    let end = p + removed;
    (p..end, b[p..p + added].iter().collect())
}

/// Length of a numbered list marker's indent, number and `.` or `)`, at
/// the start of a line's prefix; 0 for any other prefix.
fn number_len(prefix: &str) -> usize {
    let digits = prefix.trim_start();
    let indent = prefix.len() - digits.len();
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    if n > 0 && matches!(digits.as_bytes().get(n), Some(b'.' | b')')) {
        indent + n + 1
    } else {
        0
    }
}

/// The word around caret position `at` (letters, digits, `'` and `_`).
fn word_at(text: &str, at: usize) -> Option<Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    let word = |c: char| c.is_alphanumeric() || c == '\'' || c == '_';
    let before = at.checked_sub(1).and_then(|i| chars.get(i));
    if !(before.is_some_and(|c| word(*c)) && chars.get(at).is_some_and(|c| word(*c))) {
        return None;
    }
    let mut s = at;
    while s > 0 && word(chars[s - 1]) {
        s -= 1;
    }
    let mut e = at;
    while e < chars.len() && word(chars[e]) {
        e += 1;
    }
    Some(s..e)
}

/// Outer widths of a table's columns: as wide as their text, stretched to
/// fill `total`, or narrowed (widest first) to fit it.
fn column_widths(natural: &[f32], total: f32, min: f32) -> Vec<f32> {
    let n = natural.len().max(1);
    let min = min.min(total / n as f32);
    let want: Vec<f32> = natural.iter().map(|w| w.max(min)).collect();
    let sum: f32 = want.iter().sum();
    if sum <= total {
        let extra = (total - sum) / n as f32;
        return want.iter().map(|w| w + extra).collect();
    }
    let mut widths = want.clone();
    let mut fixed = vec![false; want.len()];
    let mut remaining = total;
    let mut free = want.len();
    loop {
        let share = remaining / free.max(1) as f32;
        let mut changed = false;
        for (i, w) in want.iter().enumerate() {
            if !fixed[i] && *w <= share {
                fixed[i] = true;
                remaining -= w;
                free -= 1;
                changed = true;
            }
        }
        if !changed || free == 0 {
            break;
        }
    }
    let share = (remaining / free.max(1) as f32).max(min);
    for (i, w) in widths.iter_mut().enumerate() {
        if !fixed[i] {
            *w = share;
        }
    }
    widths
}

impl Formatted {
    /// Find matches inside a field, relative to its visible text.
    fn field_hits(&self, key: FieldKey, hits: Option<(&[Range<usize>], usize)>) -> Vec<(Range<usize>, bool)> {
        let Some((hits, active)) = hits else { return Vec::new() };
        let Some(range) = self.doc.field_range(key) else { return Vec::new() };
        let first = hits.partition_point(|h| h.end <= range.start);
        let mut out = Vec::new();
        let mut rich = None;
        for (i, h) in hits.iter().enumerate().skip(first) {
            if h.start >= range.end {
                break;
            }
            let rich = rich.get_or_insert_with(|| self.doc.rich(key));
            let a = rich.visible_at(self.doc.field_offset(key, h.start));
            let b = rich.visible_at(self.doc.field_offset(key, h.end)).max(a + 1);
            out.push((a..b, i == active));
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn field_galley(
        &mut self,
        ui: &egui::Ui,
        style: &Style,
        key: FieldKey,
        look: Look,
        wrap: f32,
        hits: &[(Range<usize>, bool)],
        marks: LinkMarks,
    ) -> Arc<Galley> {
        self.field_galley_beside(ui, style, key, look, wrap, hits, marks, &Beside::default())
    }

    /// [`Self::field_galley`] with its rows around the pictures `beside` it.
    #[allow(clippy::too_many_arguments)]
    fn field_galley_beside(
        &mut self,
        ui: &egui::Ui,
        style: &Style,
        key: FieldKey,
        look: Look,
        wrap: f32,
        hits: &[(Range<usize>, bool)],
        marks: LinkMarks,
        beside: &Beside,
    ) -> Arc<Galley> {
        let source = self.doc.field_range(key).map_or("", |r| &self.doc.src[r]);
        // Only a field that can hold a note link depends on where links lead.
        let gen = if !look.mono && source.contains('[') { marks.gen } else { None };
        let id = layout_id(source, look, wrap, hits, gen);
        let id = if beside.is_none() { id } else { hash_of((id, beside.key())) };
        let doc = &self.doc;
        self.layouts.get_with(id, || {
            if look.mono {
                return beside.layout(code_job(source, look, style, wrap, hits), |job| ui.fonts_mut(|f| f.layout_job(job)));
            }
            let rich = doc.rich(key);
            let galley = field_text(ui, &rich.content.text, &rich.content.attr, look, style, wrap, hits, marks.broken, beside);
            aligned(galley, look.align, wrap)
        })
    }

    /// The misspelled words of a field drawn without a caret.
    fn field_spelling(&mut self, key: FieldKey) -> Misspelled {
        // Decoded (a cell's escaped pipes), so equal source in a cell and a
        // heading can't share positions; the kind too, for its other rules.
        let is_cell = self.doc.field_kind(key) == Some(FieldKind::Cell);
        let id = hash_of(("spelling", is_cell, &*self.doc.field_source(key), spell::generation()));
        let doc = &self.doc;
        self.layouts.misspelled(id, || {
            let content = doc.rich(key).content;
            spell::misspelled(&content.text, &prose_of(&content.text, &content.attr), None)
        })
    }

    /// Lay out every block (from cache where unchanged). Heights are exact,
    /// so the page never jumps while scrolling.
    fn layout(
        &mut self,
        ui: &egui::Ui,
        style: &Style,
        width: f32,
        hits: Option<(&[Range<usize>], usize)>,
        pics: &mut Pictures,
        marks: LinkMarks,
    ) {
        let embeds = std::mem::take(&mut self.embeds);
        let size = style.size;
        let mut geo = Vec::with_capacity(self.doc.blocks.len());
        let mut y = 0.0;
        let mut codes = 0;
        let mut floats = Floats::new(width, size);
        for i in 0..self.doc.blocks.len() {
            let (at_sides, others) = self.side_pictures(ui, i, y, &embeds, pics, &mut floats);
            y = match &self.doc.blocks[i].kind {
                Kind::Text(t) => {
                    let level = self.doc.levels.get(i).copied().unwrap_or(0);
                    floats.line(y, t.style.list.map_or(0.0, |_| floats.item_indent(level.into(), style.lists.step)))
                }
                // It takes no room itself.
                Kind::Image if !others && !at_sides.is_empty() => y,
                _ => floats.below(y),
            };
            let mut g = match self.doc.blocks[i].kind.clone() {
                Kind::Text(parts) => {
                    let s = parts.style;
                    let key = FieldKey::body(i);
                    let level = self.doc.levels.get(i).copied().unwrap_or(0);
                    let indent = (f32::from(level) * size * style.lists.step).min(width / 3.0);
                    let (marker, marker_w) = match s.list {
                        None => (Marker::None, 0.0),
                        Some(List::Bullet) => (Marker::Bullet(style.lists.bullets.at(level.into())), size * 1.4),
                        Some(List::Task) => (Marker::Check(s.checked), size * 1.5),
                        Some(List::Quote) => (Marker::None, size * 0.9),
                        Some(List::Number) => {
                            let line = &self.doc.src[self.doc.blocks[i].range.start..parts.content.start];
                            let number = line.trim().to_owned();
                            let f = TextFormat { font_id: crate::theme::note(size), color: style.accent, ..Default::default() };
                            let n = self.layouts.get(ui, hash_of(("n", &number, size.to_bits())), || LayoutJob::single_section(number, f));
                            let w = (n.size().x + size * 0.55).max(size * 1.4);
                            (Marker::Number(n), w)
                        }
                    };
                    let x = indent + marker_w;
                    let wrap = (width - x).max(MIN_WRAP);
                    let above = match s.heading {
                        0 => 0.0,
                        1 => size * 0.75,
                        2 => size * 0.6,
                        3 => size * 0.45,
                        _ => size * 0.3,
                    };
                    let below = if s.heading > 0 { size * 0.2 } else { 0.0 };
                    let pad = (size * 0.12).round();
                    let look = Look { kind: text_kind(s), strong: false, mono: false, language: None, align: Align::Min };
                    let beside = floats.beside(y + above + pad);
                    // A quote's bar is as long as the quote, so all of it
                    // stays beside the picture.
                    let beside = if s.list == Some(List::Quote) { beside.throughout() } else { beside };
                    let galley = self.field_galley_beside(ui, style, key, look, wrap, &[], marks, &beside);
                    let indent = indent + beside.first_left();
                    let height = above + pad + galley.size().y + pad + below;
                    let hit = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
                    Geo {
                        top: y,
                        height,
                        fields: vec![FieldGeo { key, text: vec2(x, above + pad), wrap, galley, look, hit, hits: Vec::new(), view: None, beside }],
                        deco: Deco::Line { marker, indent, marker_w, quote: s.list == Some(List::Quote) },
                        tiles: Vec::new(),
                    }
                }
                Kind::Table(t) => {
                    let cols = t.cols.max(1);
                    let cell_pad = CELL_PAD * style.zoom;
                    let aligns = if style.columns { t.aligns } else { Vec::new() };
                    // Only the cells there are: one a short row leaves out
                    // is empty, as wide as its padding.
                    let mut natural = vec![2.0 * cell_pad.x; cols];
                    for (r, row) in t.rows.iter().enumerate() {
                        for (c, w) in natural.iter_mut().enumerate().take(row.cells.len()) {
                            let key = FieldKey { block: i, row: r, col: c };
                            let g = self.field_galley(ui, style, key, cell_look(r, None), f32::INFINITY, &[], marks);
                            *w = w.max(g.size().x + 2.0 * cell_pad.x);
                        }
                    }
                    let blank = self.layouts.get(ui, hash_of(("blank cell", style.size.to_bits())), || {
                        field_job("", &[], cell_look(1, None), style, 1.0, &[], marks.broken, &[])
                    });
                    let widths = column_widths(&natural, width, size * 3.0);
                    let mut xs = vec![0.0];
                    for w in &widths {
                        xs.push(xs.last().copied().unwrap_or(0.0) + w);
                    }
                    let mut fields = Vec::new();
                    let mut ys = vec![0.0];
                    let top = size * 0.3;
                    for (r, row) in t.rows.iter().enumerate() {
                        let row_top = top + ys.last().copied().unwrap_or(0.0);
                        let mut row_h: f32 = blank.size().y + 2.0 * cell_pad.y;
                        let start = fields.len();
                        for c in 0..row.cells.len().min(cols) {
                            let key = FieldKey { block: i, row: r, col: c };
                            let look = cell_look(r, aligns.get(c).copied());
                            let (pad, wrap) = cell_inset(widths[c], cell_pad.x);
                            let galley = self.field_galley(ui, style, key, look, wrap, &[], marks);
                            row_h = row_h.max(galley.size().y + 2.0 * cell_pad.y);
                            fields.push(FieldGeo {
                                key,
                                text: vec2(xs[c] + pad, row_top + cell_pad.y),
                                wrap,
                                galley,
                                look,
                                hit: Rect::NOTHING,
                                hits: Vec::new(),
                                view: None,
                                beside: Beside::default(),
                            });
                        }
                        for f in &mut fields[start..] {
                            let c = f.key.col;
                            f.hit = Rect::from_min_max(egui::pos2(xs[c], row_top), egui::pos2(xs[c + 1], row_top + row_h));
                        }
                        ys.push(ys.last().copied().unwrap_or(0.0) + row_h);
                    }
                    let rows: Vec<f32> = ys.iter().map(|y| y + top).collect();
                    let height = top + ys.last().copied().unwrap_or(0.0) + TABLE_STRIP;
                    Geo { top: y, height, fields, deco: Deco::Table { cols: xs, rows, blank, pad: cell_pad, aligns }, tiles: Vec::new() }
                }
                Kind::Code(_) | Kind::Raw => {
                    let key = FieldKey::body(i);
                    let info = match &self.doc.blocks[i].kind {
                        Kind::Code(c) => Some(c.lang.clone()),
                        _ => None,
                    };
                    let language = info.as_deref().and_then(syntax::of_block);
                    let look = Look { kind: Block::Plain, strong: false, mono: true, language, align: Align::Min };
                    let code = if info.is_some() { style.code } else { style.code.bare() };
                    let source = self.doc.field_range(key).map_or("", |r| &self.doc.src[r]);
                    let frame = code.frame(ui, width, source);
                    let wrap = frame.view.width();
                    let galley = self.field_galley(ui, style, key, look, wrap, &[], marks);
                    let margin = (size * 0.4).round();
                    let frame = frame.hold(galley.size().y).translate(vec2(0.0, margin));
                    let nth = codes;
                    codes += 1;
                    if self.code_x.len() < codes {
                        self.code_x.push(0.0);
                    }
                    let room = code::overflow(&code, galley.size().x, wrap);
                    // Code made narrower is never left scrolled out of view.
                    self.code_x[nth] = self.code_x[nth].clamp(0.0, room);
                    Geo {
                        top: y,
                        height: frame.all.height() + 2.0 * margin,
                        fields: vec![FieldGeo {
                            key,
                            text: frame.view.min.to_vec2() - vec2(self.code_x[nth], 0.0),
                            wrap,
                            galley,
                            look,
                            hit: frame.all,
                            hits: Vec::new(),
                            view: Some(frame.view),
                            beside: Beside::default(),
                        }],
                        deco: Deco::Code(CodeDeco { frame, info, nth, room }),
                        tiles: Vec::new(),
                    }
                }
                Kind::Rule => Geo { top: y, height: size * 1.4, fields: Vec::new(), deco: Deco::Rule, tiles: Vec::new() },
                Kind::Equation(e) => {
                    let galley = self.equation_galley(ui, style, &e.tex, width);
                    let pad = (size * 0.5).round();
                    let size = galley.size();
                    let place = vec2(((width - size.x) / 2.0).max(0.0).round(), pad);
                    Geo { top: y, height: size.y + 2.0 * pad, fields: Vec::new(), deco: Deco::Equation(galley, place), tiles: Vec::new() }
                }
                // Its pictures are placed below, with every block's.
                Kind::Image => Geo { top: y, height: 0.0, fields: Vec::new(), deco: Deco::Pictures, tiles: Vec::new() },
            };
            // Matches are marked where they show: a mark never moves the text,
            // and a letter found all over a long note would lay out all of it.
            for f in g.fields.iter_mut().filter(|_| hits.is_some()) {
                if self.view.is_none_or(|view| view.y_range().intersects(f.hit.translate(vec2(0.0, y)).y_range())) {
                    f.hits = self.field_hits(f.key, hits);
                    if !f.hits.is_empty() {
                        f.galley = self.field_galley_beside(ui, style, f.key, f.look, f.wrap, &f.hits, marks, &f.beside);
                    }
                }
            }
            if others || at_sides.is_empty() {
                let below = floats.below(y) - y;
                self.place_pictures(ui, style, i, &mut g, width, below, &embeds, pics);
            }
            g.tiles.extend(at_sides.into_iter().map(|t| Tile { rect: t.rect.translate(vec2(0.0, -y)), ..t }));
            y += g.height;
            geo.push(g);
        }
        self.embeds = embeds;
        self.total = floats.below(y);
        self.geo = geo;
        self.laid = self.version;
        self.code_x.truncate(codes);
    }

    /// Put the pictures of block `i` that have a side there, from `y` on:
    /// their tiles (relative to the column's top-left), and whether the
    /// block has other pictures.
    fn side_pictures(&self, ui: &egui::Ui, i: usize, y: f32, embeds: &[Embed], pics: &mut Pictures, floats: &mut Floats) -> (Vec<Tile>, bool) {
        let range = &self.doc.blocks[i].range;
        let lo = embeds.partition_point(|e| e.markup.start < range.start);
        let mut tiles = Vec::new();
        let mut others = false;
        for (k, e) in embeds.iter().enumerate().skip(lo).take_while(|(_, e)| e.markup.start < range.end) {
            let side = pics.look.side(e);
            match side.and_then(|side| Some((side, view::size_of(pics, ui.ctx(), e, floats.column())?))) {
                Some((side, size)) => tiles.push(Tile { embed: k, rect: floats.put(side, y, size), label: None, side: Some(side) }),
                None => others = true,
            }
        }
        (tiles, others)
    }

    /// Put the other pictures of block `i` under its text: shown as pictures, or
    /// as labels in a line of nothing but images when they aren't (a web
    /// address, or Settings shows images as links). A block's height grows
    /// by the room they take, so the page never jumps.
    /// They go no higher than `below`, where the pictures at the sides end.
    // The block's geometry and what the pictures are drawn with are separate.
    #[allow(clippy::too_many_arguments)]
    fn place_pictures(&mut self, ui: &egui::Ui, style: &Style, i: usize, g: &mut Geo, width: f32, below: f32, embeds: &[Embed], pics: &mut Pictures) {
        let range = self.doc.blocks[i].range.clone();
        let lo = embeds.partition_point(|e| e.markup.start < range.start);
        let hi = lo + embeds[lo..].partition_point(|e| e.markup.start < range.end);
        let only_pictures = matches!(g.deco, Deco::Pictures);
        if lo == hi && !only_pictures {
            return;
        }
        let size = style.size;
        // A list item's pictures line up with its text.
        let x = match g.deco {
            Deco::Line { .. } => g.fields.first().map_or(0.0, |f| f.text.x),
            _ => 0.0,
        };
        let at_side = |e: &Embed, look: &view::Look| look.side(e).is_some() && e.file.is_some();
        let column = (width - x).max(MIN_WRAP);
        let inline = pics.look.display == ImageDisplay::Inline;
        let mut placed: Vec<(usize, Vec2, Option<Arc<Galley>>)> = Vec::new();
        for (k, e) in embeds[lo..hi].iter().enumerate() {
            if at_side(e, &pics.look) {
                continue;
            }
            let picture = if inline { view::size_of(pics, ui.ctx(), e, column) } else { None };
            match picture {
                Some(room) => placed.push((lo + k, room, None)),
                // Elsewhere the image's text is in the line already.
                None if only_pictures => {
                    let alt = self.doc.src.get(e.alt.clone()).map_or("", |a| links::read_alt(a, e.cell).0.trim());
                    let name = match (&e.file, alt.is_empty()) {
                        (_, false) => alt.to_owned(),
                        (Some(file), true) => file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned()),
                        (None, true) => view::link_text(e, &self.doc.src).unwrap_or_default(),
                    };
                    let format = TextFormat { font_id: crate::theme::note(size), color: style.accent, ..Default::default() };
                    let label = self.layouts.get(ui, hash_of(("picture label", &name, size.to_bits())), || LayoutJob::single_section(name, format));
                    let room = vec2(label.size().x + size * 1.4, label.size().y.max(size));
                    placed.push((lo + k, room, Some(label)));
                }
                None => {}
            }
        }
        if placed.is_empty() && !only_pictures {
            return;
        }
        let sizes: Vec<Vec2> = placed.iter().map(|p| p.1).collect();
        let (offsets, height) = view::flow(&sizes, column);
        let top = if only_pictures { size * 0.3 } else { g.height + size * 0.3 }.max(below);
        g.tiles = placed
            .into_iter()
            .zip(offsets)
            .map(|((embed, room, label), off)| Tile { embed, rect: Rect::from_min_size(egui::pos2(x + off.x, top + off.y), room), label, side: None })
            .collect();
        g.height = top + height + if only_pictures { size * 0.3 } else { size * 0.4 };
    }
}

// ---------------------------------------------------------------------------
// Keeping state in step with the note
// ---------------------------------------------------------------------------

impl Formatted {
    /// What the toolbar's buttons show as on.
    pub(super) fn styles_on(&self) -> toolbar::On {
        self.on.as_ref().map(|(_, on)| *on).unwrap_or_default()
    }

    /// Look again after a change to the text, the selection or the style
    /// typed next. Whether the toolbar, drawn before the note, is out of
    /// date.
    fn update_styles_on(&mut self, word: bool) -> bool {
        let now = (self.version, self.sel.clone(), self.style());
        if self.on.as_ref().is_some_and(|(at, _)| *at == now) {
            return false;
        }
        let was = self.styles_on();
        let on = self.find_styles_on(word);
        self.on = Some((now, on));
        on != was
    }

    fn find_styles_on(&self, word: bool) -> toolbar::On {
        let all = |c: &Content, r: &Range<usize>| rich::ALL_MARKS.into_iter().filter(|&m| c.all_have(r.clone(), m)).fold(0, |marks, m| marks | m);
        let line = |b: usize| self.doc.line(b).map(|p| p.style).unwrap_or_default();
        match self.sel.focus {
            Focus::Block(_) => toolbar::On::default(),
            Focus::Field(key) => {
                let LineStyle { heading: level, list, .. } = line(key.block);
                let (c, r) = (&self.content, &self.sel.range);
                let at = c.inherit(r.start);
                let marks = match self.style() {
                    Some(marks) if r.is_empty() => marks,
                    // What a click on the button would change.
                    _ => match word_at(&c.text, r.start).filter(|_| word && r.is_empty()) {
                        Some(word) => all(c, &word),
                        None if r.is_empty() => at.marks,
                        None => all(c, r),
                    },
                };
                toolbar::On { level, list, marks, link: r.is_empty() && at.link.is_some(), ..Default::default() }
            }
            Focus::Span(span) => {
                let mut lines = self.covered(&span).filter(|&b| self.doc.line(b).is_some_and(|p| !p.content.is_empty())).map(line);
                let first = lines.next().unwrap_or_default();
                let mut on = toolbar::On { level: first.heading, list: first.list, ..Default::default() };
                for l in lines {
                    on.level = if l.heading == on.level { on.level } else { 0 };
                    on.list = on.list.filter(|_| l.list == on.list);
                    if on.level == 0 && on.list.is_none() {
                        break;
                    }
                }
                // Until one of them doesn't have any (far enough for more
                // lines than anyone checks by eye).
                let mut marks = None;
                for (key, r) in span.each_field(&self.doc).take(500) {
                    let c = self.doc.rich(key).content.slice(r);
                    if self.doc.field_kind(key) != Some(FieldKind::Literal) && !c.text.trim().is_empty() {
                        let own = all(&c, &(0..c.len()));
                        marks = Some(marks.unwrap_or(own) & own);
                        if marks == Some(0) {
                            break;
                        }
                    }
                }
                on.marks = marks.unwrap_or(0);
                on
            }
        }
    }

    pub(super) fn history_buttons(&self) -> toolbar::HistoryButtons {
        toolbar::HistoryButtons { undo: self.history.can_undo(), redo: self.history.can_redo() }
    }

    /// The note as last read here, if it is still `text`.
    pub(super) fn doc_of(&self, text: &str) -> Option<&Doc> {
        (self.doc.src == text).then_some(&self.doc)
    }

    /// An input method's unfinished text won't be finished here: put the
    /// lines it was replacing back into `text`. Whether there were any.
    pub(super) fn give_back(&mut self, text: &mut String) -> bool {
        if self.replacing.take() != Some(self.version) || *text != self.doc.src {
            return false;
        }
        self.history.join = Join::Auto;
        let old = text.clone();
        let Some(sel) = self.history.undo(text) else { return false };
        self.history.forget_undone();
        self.reparse(text);
        self.set_changed(sel);
        if self.follows {
            self.note_changes(old, text);
        }
        true
    }

    /// What Vim's insert mode types is one undo step.
    pub(super) fn group_typing(&mut self, on: bool) {
        self.history.group(on);
    }

    /// Start over after the mode switches: the source editor's history and
    /// this one can't both be right about the same text.
    pub(super) fn reset_history(&mut self, inserting: bool) {
        self.history.clear();
        self.group_typing(inserting);
        self.deferred.clear();
        self.pending = None;
        self.link = None;
        // Provisional input-method text is dropped, never written later.
        self.buf.clone_from(&self.content.text);
    }

    /// Take in a change the rest of the editor made to the note (a picture
    /// dropped in, or pointed at another file) as one undo step; the caret
    /// goes to source characters `selection` of the new text.
    pub(super) fn changed_outside(&mut self, old: &str, text: &str, selection: Range<usize>, now: f64) {
        let before = self.sel.clone();
        self.reparse(text);
        self.link = None;
        self.select_chars(text, selection);
        self.history.record(old, text, before, self.sel.clone(), EditKind::Other, now);
        // The caret's field may be another one now: typing goes on there
        // (as it does after an earlier change still waiting for that).
        self.want_focus |= self.active;
    }

    /// Find the note's images again if the text, the note or the notes
    /// folder changed since they were last found.
    fn find_images(&mut self, text: &str, root: &Path) {
        let fresh = self.embeds_for.as_ref().is_some_and(|(v, rel, r)| *v == self.version && *rel == self.rel && r == root);
        if !fresh {
            self.embeds = view::embeds(text, root, &self.rel);
            self.embeds_for = Some((self.version, Rc::clone(&self.rel), root.to_path_buf()));
        }
    }

    /// The place in the text that was drawn at `y` on screen last. `None` in
    /// the margin above the text or if the text changed since.
    fn place_at(&self, y: f32) -> Option<Held> {
        let y = y - self.origin.y;
        if y < 0.0 || self.geo.len() != self.doc.blocks.len() {
            return None;
        }
        let block = self.geo.partition_point(|g| g.top <= y).checked_sub(1)?;
        let g = &self.geo[block];
        let y = y - g.top;
        // A line of its text, by a character: a zoomed line wraps elsewhere.
        for (field, f) in g.fields.iter().enumerate() {
            if (f.text.y..f.text.y + f.galley.size().y).contains(&y) {
                let at = f.galley.cursor_from_pos(vec2(0.0, y - f.text.y));
                let row = f.galley.pos_from_cursor(at);
                return Some(Held { block, text: Some((field, at)), part: (y - f.text.y - row.top()) / row.height().max(1.0) });
            }
        }
        Some(Held { block, text: None, part: y / g.height.max(1.0) })
    }

    /// Where `held` is now, below the top of the text.
    fn y_of(&self, held: &Held) -> Option<f32> {
        let g = self.geo.get(held.block)?;
        let Some((field, at)) = held.text else { return Some(g.top + held.part * g.height) };
        let f = g.fields.get(field)?;
        let row = f.galley.pos_from_cursor(at);
        Some(g.top + f.text.y + row.top() + held.part * row.height())
    }

    /// Where the caret is on screen this frame (the left edge of a selected
    /// block).
    fn caret_rect(&self, origin: Pos2, width: f32) -> Option<Rect> {
        match self.sel.focus {
            Focus::Field(key) => {
                let (k, galley, pos) = self.galley.as_ref()?;
                (*k == key).then(|| galley.pos_from_cursor(CCursor::new(self.sel.range.end)).translate(pos.to_vec2()))
            }
            Focus::Block(b) => self.geo.get(b).map(|g| {
                let all = g.whole(width).translate(origin.to_vec2());
                Rect::from_min_size(all.min, vec2(width.min(2.0), all.height()))
            }),
            Focus::Span(s) => self.spot_rect(s.head, width.min(2.0)).map(|r| r.translate(origin.to_vec2())),
        }
    }

    /// Nothing typed is waiting to be written into the note.
    pub(super) fn idle(&self) -> bool {
        self.deferred.is_empty() && self.buf == self.content.text && !self.finishing_equation()
    }

    /// Input is waiting for the next frame (behind a command).
    pub(super) fn queued(&self) -> bool {
        !self.deferred.is_empty()
    }

    /// How many input events are waiting.
    pub(super) fn queued_len(&self) -> usize {
        self.deferred.len()
    }

    /// Parse again if the note changed outside this editor (a reload, find
    /// and replace in another mode, a restored version). The history no
    /// longer applies to such a text.
    fn sync(&mut self, text: &str) {
        if self.version == 0 || self.doc.src != text || std::mem::take(&mut self.stale) {
            self.stale = false;
            self.reparse(text);
            self.history.clear();
            self.link = None;
            let sel = self.sel.clone();
            self.set_sel(sel);
        }
    }

    /// How Markdown is read changed: read the note again on the next frame.
    pub(super) fn read_again(&mut self) {
        self.stale = true;
        self.layouts = Layouts::default();
    }

    fn reparse(&mut self, text: &str) {
        self.doc = Doc::parse(text);
        self.version += 1;
    }

    fn field_len(&self, key: FieldKey) -> usize {
        self.doc.rich(key).len()
    }

    /// A valid selection for `caret` in the current document.
    fn resolve(&self, caret: Caret) -> Sel {
        let last = self.doc.blocks.len().saturating_sub(1);
        match caret {
            Caret::Field(key, at) => {
                if self.doc.field_kind(key).is_some() {
                    let n = self.field_len(key);
                    Sel::caret(key, at.min(n))
                } else {
                    self.enter_block(key.block.min(last), false, None)
                }
            }
            Caret::Block(b) => self.enter_block(b.min(last), false, None),
            Caret::Source(at) => self.resolve(self.doc.locate(at.min(self.doc.src.len()))),
        }
    }

    /// Where the caret goes entering block `b`: at its end (coming from below
    /// or the right) or its start, nearest to `x` when moving up or down.
    fn enter_block(&self, b: usize, from_end: bool, x: Option<f32>) -> Sel {
        let Some(blk) = self.doc.blocks.get(b) else { return Sel::caret(FieldKey::body(0), 0) };
        let key = match &blk.kind {
            Kind::Rule | Kind::Image | Kind::Equation(_) => return Sel::block(b),
            Kind::Table(t) => {
                let row = if from_end { t.rows.len().saturating_sub(1) } else { 0 };
                let col = x
                    .and_then(|x| match &self.geo.get(b)?.deco {
                        Deco::Table { cols, .. } => cols.get(1..)?.iter().position(|&right| x < right),
                        _ => None,
                    })
                    .unwrap_or(if from_end { t.cols.saturating_sub(1) } else { 0 });
                FieldKey { block: b, row, col: col.min(t.cols.saturating_sub(1)) }
            }
            _ => FieldKey::body(b),
        };
        let at = match x {
            Some(x) => self.caret_at_x(key, x, from_end),
            None if from_end => self.field_len(key),
            None => 0,
        };
        Sel::caret(key, at)
    }

    fn field_geo(&self, key: FieldKey) -> Option<Cow<'_, FieldGeo>> {
        self.geo.get(key.block)?.field(key)
    }

    /// The caret position in `key` nearest to `x` on its last (or first) row.
    fn caret_at_x(&self, key: FieldKey, x: f32, last_row: bool) -> usize {
        let Some(f) = self.field_geo(key) else {
            return if last_row { self.field_len(key) } else { 0 };
        };
        let g = &f.galley;
        let y = if last_row { (g.rect.max.y - 1.0).max(0.0) } else { 1.0 };
        g.cursor_from_pos(vec2(x - f.text.x, y)).index.0.min(self.field_len(key))
    }

    /// The galley the focused field shows now.
    fn focused_galley(&self, key: FieldKey) -> Option<Arc<Galley>> {
        match &self.galley {
            Some((k, g, _)) if *k == key => Some(Arc::clone(g)),
            _ => self.field_geo(key).map(|f| Arc::clone(&f.galley)),
        }
    }

    /// The caret's x (relative to the column) in the focused field.
    fn caret_x(&self, key: FieldKey, at: usize) -> Option<f32> {
        let g = self.focused_galley(key)?;
        let f = self.field_geo(key)?;
        Some(f.text.x + g.pos_from_cursor(CCursor::new(at)).min.x)
    }

    fn set_sel(&mut self, sel: Sel) {
        let was = std::mem::replace(&mut self.sel, sel);
        self.lead = None;
        // Keep it valid for the current document.
        match self.sel.focus {
            Focus::Field(key) if self.doc.field_kind(key).is_some() => {}
            Focus::Field(key) => {
                self.sel = self.resolve(Caret::Field(key, self.sel.range.start));
            }
            Focus::Block(b) if matches!(self.doc.blocks.get(b).map(|b| &b.kind), Some(Kind::Rule | Kind::Image | Kind::Equation(_))) => {}
            Focus::Block(b) => self.sel = self.resolve(Caret::Block(b)),
            Focus::Span(s) => self.sel = self.renewed(&s),
        }
        if let Focus::Field(key) = self.sel.focus {
            self.content = self.doc.rich(key).content;
            let n = self.content.len();
            self.sel.range = line_endings::range_outside(&self.content.text, &(self.sel.range.start.min(n)..self.sel.range.end.min(n)));
            self.sel.back &= !self.sel.range.is_empty();
            self.buf.clone_from(&self.content.text);
        } else {
            self.content = Content::default();
            self.buf.clear();
        }
        let moved_field = was.focus != self.sel.focus;
        if moved_field || was.range != self.sel.range {
            self.pending = None;
        }
        if moved_field && self.active {
            // Keyboard focus follows the caret to its new field.
            self.want_focus = true;
        }
        self.push_cursor = true;
        self.goal_x = None;
        if self.scroll == Scroll::None {
            self.scroll = Scroll::Reveal;
        }
    }

    /// The selection after a change to what is selected.
    fn set_changed(&mut self, sel: Sel) {
        let still = self.scroll == Scroll::None;
        self.set_sel(sel);
        if still && matches!(self.sel.focus, Focus::Span(_)) {
            self.scroll = Scroll::Selection;
        }
    }

    /// Select source byte `at` (a jump from the outline or a search).
    fn select_at(&mut self, at: usize) {
        let sel = self.resolve(Caret::Source(at));
        self.set_sel(sel);
    }

    /// Select source characters `range` (a find match, or what was selected
    /// before the text was rewritten from outside).
    fn select_chars(&mut self, text: &str, range: Range<usize>) {
        let spot = |at: usize| self.resolve(Caret::Source(commands::byte_at(text, at))).head();
        let start = spot(range.start);
        self.select_spots(start, if range.is_empty() { start } else { spot(range.end) });
    }

    /// Replace the note with `text`, recording one undo step from `before`
    /// to `after` (computed once the new text is parsed).
    fn apply_with(&mut self, cx: &mut Cx, text: String, before: Sel, after: impl FnOnce(&Self) -> Sel, kind: EditKind) {
        // What the text shows stays the same, and so do places in it.
        let text = rich::addresses_again(&self.doc, rich::Change { text, caret: Caret::Block(0) }).text;
        if text == cx.note.text {
            let sel = after(self);
            self.set_changed(sel);
            return;
        }
        let old = std::mem::replace(&mut cx.note.text, text);
        self.reparse(&cx.note.text);
        let sel = after(self);
        self.set_changed(sel);
        self.history.record(&old, &cx.note.text, before, self.sel.clone(), kind, cx.now);
        if self.follows {
            self.note_changes(old, &cx.note.text);
        }
        cx.output.changed = true;
        cx.ctx.request_repaint();
    }

    /// Keep what a change to several lines did to each, for what waits
    /// between them.
    fn note_changes(&mut self, old: String, new: &str) {
        let edits = line_edits(&old, new);
        if edits.len() > 1 {
            self.changes.push((old, edits));
        }
    }

    /// Take the places something waits at through those changes.
    pub(super) fn lead(&mut self, marks: &mut Marks) {
        for (old, edits) in self.changes.drain(..) {
            marks.follow(&old);
            marks.follow_edits(&edits, &links::apply(&old, &edits));
        }
    }

    fn apply(&mut self, cx: &mut Cx, text: String, caret: Caret, kind: EditKind) {
        let before = self.sel.clone();
        let rich::Change { text, caret } = rich::addresses_again(&self.doc, rich::Change { text, caret });
        self.apply_with(cx, text, before, |s| s.resolve(caret), kind);
    }

    fn apply_sel(&mut self, cx: &mut Cx, text: String, sel: Sel, kind: EditKind) {
        let before = self.sel.clone();
        self.apply_with(cx, text, before, |_| sel, kind);
    }

    /// Write the `TextEdit`'s changed text into the note.
    fn commit(&mut self, cx: &mut Cx, before: Range<usize>) {
        let Focus::Field(key) = self.sel.focus else { return };
        if self.buf == self.content.text {
            return;
        }
        let after = self.sel.range.clone();
        let (range, insert) = diff(&self.content.text, &self.buf, Some(after.end));
        let next = self.pending.take();
        let name = next.as_ref().and_then(|next| next.name.clone()).filter(|name| range.is_empty() && name.at == (self.version, range.start));
        if let Some(Name { after, since, was, .. }) = name.as_ref().filter(|name| insert.starts_with(|c| name.has(c))) {
            // Those marks belong to a name, so they are put back.
            let (version, after) = (self.version, *after);
            if let Some(was) = was {
                let text = was.in_place_of(&cx.note.text);
                self.apply(cx, text, Caret::Field(key, was.caret), EditKind::Other);
            } else {
                if since.is_some() {
                    self.undo(cx, false);
                }
                self.undo(cx, false);
            }
            if self.version != version {
                let insert: String = since.iter().copied().chain(insert.chars()).collect();
                let at = self.sel.range.end;
                self.pending = next.filter(|next| next.chosen).map(|next| Next { from: at, after, back: false, name: None, ..next });
                self.buf.insert_str(commands::byte_at(&self.buf, at), &insert);
                let caret = at + insert.chars().count();
                self.sel.range = caret..caret;
                self.push_cursor = true;
                let since = since.iter().count();
                self.commit(cx, at..at);
                self.named = Some((self.version, since));
                return;
            }
        }
        let mut typed = insert.chars();
        let since = typed.next().filter(|&c| ".?:+@{".contains(c) && typed.next().is_none());
        let name = name.filter(|name| since.is_some() && name.since.is_none() && name.more != "_");
        let was = name.as_ref().and_then(|name| name.was.as_ref()).map(|was| (was.in_place_of(&cx.note.text), was.caret));
        let kind = if insert.is_empty() { EditKind::Deleting } else { EditKind::Typing };
        // Spaces typed at the start are not some that a word left behind.
        let left = insert.is_empty() || self.lead.is_some();
        let mut want = std::mem::take(&mut self.buf);
        let lead = self.lead.take().filter(|_| range == (0..0) && !insert.trim().is_empty());
        let change = match lead {
            Some(lead) => {
                want.insert_str(insert.len(), &lead);
                self.typing(key, range.clone(), &format!("{insert}{lead}"), next.as_ref())
            }
            None => self.typing(key, range.clone(), &insert, next.as_ref()),
        };
        let caret = change.caret;
        let sel = |s: &Self| {
            if !matches!(caret, Caret::Field(at, _) if at == key) {
                // In the empty line below pictures left alone.
                return s.resolve(caret);
            }
            let gone = s.dropped(key, &want).map_or(0, str::len);
            Sel::field(key, after.start.saturating_sub(gone)..after.end.saturating_sub(gone))
        };
        self.apply_with(cx, change.text, Sel::field(key, before), sel, kind);
        self.lead = self.dropped(key, &want).filter(|_| left).map(str::to_owned);
        self.typed = true;
        let caret = range.start + insert.chars().count();
        self.pending = next.and_then(|next| self.once_typed(next, range.start, &insert));
        if let (Some(next), Some(name)) = (&mut self.pending, name) {
            let was = was.map(|(old, caret)| Was::new(&old, &cx.note.text, caret));
            next.name = Some(Name { at: (self.version, caret), since, was, ..name });
        }
        if range.is_empty() {
            self.finish_typed(cx, key, range.start..caret);
        }
    }

    /// The style chosen for what is typed next.
    fn style(&self) -> Option<u8> {
        self.pending.as_ref().filter(|next| !next.back).map(|next| next.marks)
    }

    /// What `next` is once `insert` replaced what was after `at`.
    fn once_typed(&self, next: Next, at: usize, insert: &str) -> Option<Next> {
        let caret = at + insert.chars().count();
        let spaces = insert.chars().rev().take_while(|c| c.is_whitespace()).count();
        let from = if spaces == caret - at && !next.back { next.from.min(at) } else { caret - spaces };
        let (mut back, mut after) = (next.back && spaces == 0, next.after);
        if insert.is_empty() {
            let before = at.checked_sub(1).and_then(|i| self.content.text.chars().nth(i).zip(self.content.attr.get(i)));
            let before = before.filter(|(c, _)| !c.is_whitespace()).map(|(_, attr)| attr.marks);
            let same = next.chosen && before.is_some_and(|marks| next.marks & !marks == 0);
            if next.after.is_some_and(|end| at < end) {
                if !same {
                    return None;
                }
                after = None;
            }
            back = next.chosen && after != Some(at) && before.is_some_and(|marks| marks & !next.marks != 0);
        }
        Some(Next { from, after, back, name: None, ..next })
    }

    /// The note with `insert` in place of `range`, in the style of `next`
    /// or else of the text around it.
    fn typing(&self, key: FieldKey, range: Range<usize>, insert: &str, next: Option<&Next>) -> rich::Change {
        if insert.is_empty() {
            return rich::delete(&self.doc, key, range);
        }
        let Some(Next { marks, from, .. }) = next.filter(|next| !next.back) else {
            return rich::edit(&self.doc, key, range.clone(), insert, &typing_attr(&self.content, &range));
        };
        let spaces: String = self.content.text.chars().take(range.start).skip(*from).collect();
        let spaces = if !spaces.chars().all(char::is_whitespace) { "" } else { &spaces };
        let start = range.start - spaces.chars().count();
        rich::edit(&self.doc, key, start..range.end, &format!("{spaces}{insert}"), &styled(&self.content, *marks, range.start))
    }

    /// Turn what the text just typed at `typed` finished (a marker, a link,
    /// marks around text) into what it stands for.
    fn finish_typed(&mut self, cx: &mut Cx, key: FieldKey, typed: Range<usize>) {
        let chars = self.content.text.chars().enumerate().take(typed.end).skip(typed.start);
        let ends: Vec<_> = chars.filter(|&(_, c)| " ]*_`~=)$".contains(c)).collect();
        let n = self.content.len();
        for (i, c) in ends {
            // Each may have taken characters before the next one.
            let at = (i + 1).saturating_sub(n.saturating_sub(self.content.len()));
            match c {
                ' ' => self.autoformat(cx, key, at),
                ']' => self.autolink(cx, key, at),
                _ => self.autostyle(cx, key, at),
            }
        }
    }

    /// `**bold**` and the like typed as plain text up to `at` becomes what
    /// it stands for, as its own undo step, and what is typed after it is as
    /// before.
    fn autostyle(&mut self, cx: &mut Cx, key: FieldKey, at: usize) {
        if !cx.settings.editor_format_as_you_type || !matches!(self.doc.field_kind(key), Some(FieldKind::Line | FieldKind::Cell)) {
            return;
        }
        let caret = self.sel.range.end;
        let Some(typed) = rich::Typed::ending_at(&self.content, at, at == caret) else { return };
        let Some(text) = typed.apply(&self.doc, key) else { return };
        let next = self.pending.take().unwrap_or_else(|| Next::new(self.content.inherit(caret).marks, caret, false));
        let was = next.after;
        let after = if next.chosen { was.map(|at| typed.moved(at)) } else { Some(typed.styled().end) };
        self.pending = Some(Next { back: false, ..next });
        let more = typed.goes_on(&self.content).filter(|_| at == caret);
        // In Vim's insert mode undo takes back all that was typed.
        let old = (more.is_some() && self.history.grouped()).then(|| cx.note.text.clone());
        self.apply_typed(cx, text, key, typed.styled().start, caret);
        let name = more.map(|more| {
            let old = old.map(|old| Was::new(&old, &cx.note.text, caret));
            Name { at: (self.version, self.sel.range.end), more, after: was, since: None, was: old }
        });
        self.pending = self.pending.take().map(|next| Next { after, name, ..next });
    }

    /// Apply what typing turned into something else, from `start` on. The
    /// caret goes to where `caret`, somewhere after it, comes to be. A style
    /// chosen for what is typed next stays on.
    fn apply_typed(&mut self, cx: &mut Cx, text: String, key: FieldKey, start: usize, caret: usize) {
        let next = self.pending.take();
        let left = self.content.len().saturating_sub(caret);
        let before = self.sel.clone();
        self.apply_with(cx, text, before, |f| Sel::caret(key, f.field_len(key).saturating_sub(left)), EditKind::Other);
        let now = self.sel.range.end;
        let moved = |at: usize| if at <= start { at } else { (at + now).saturating_sub(caret).max(start) };
        self.pending = next.map(|next| Next { from: moved(next.from), after: next.after.map(moved), ..next });
    }

    /// The spaces at the start of `want` that field `key` left out when it
    /// was written there.
    fn dropped<'a>(&self, key: FieldKey, want: &'a str) -> Option<&'a str> {
        let rest = want.trim_start_matches(rich::LEAD);
        let lead = &want[..want.len() - rest.len()];
        (!lead.is_empty() && !rest.is_empty() && self.doc.rich(key).content.text == rest).then_some(lead)
    }

    /// Take characters `range` out of field `key`.
    fn cut(&mut self, cx: &mut Cx, key: FieldKey, range: Range<usize>, kind: EditKind) {
        let change = rich::delete(&self.doc, key, range.clone());
        let mut want = self.doc.rich(key).content.text;
        want.replace_range(rich::byte_of(&want, range.start)..rich::byte_of(&want, range.end), "");
        self.apply(cx, change.text, change.caret, kind);
        self.lead = self.dropped(key, &want).map(str::to_owned).filter(|_| self.sel == Sel::field(key, 0..0));
    }

    /// `[[name]]` or `[[name|text]]` typed as plain text becomes a link to
    /// that note, as its own undo step (undo leaves the brackets as typed).
    fn autolink(&mut self, cx: &mut Cx, key: FieldKey, at: usize) {
        if !matches!(self.doc.field_kind(key), Some(FieldKind::Line | FieldKind::Cell)) {
            return;
        }
        let c = &self.content;
        let chars: Vec<char> = c.text.chars().take(at).collect();
        let Some(close) = chars.len().checked_sub(2).filter(|&i| chars[i..] == [']', ']']) else { return };
        let Some(open) = (0..close.saturating_sub(1)).rev().find(|&i| chars[i] == '[' && chars[i + 1] == '[') else { return };
        let inner: String = chars[open + 2..close].iter().collect();
        if inner.trim().is_empty() || inner.contains(['[', ']', '\n', '\t']) || inner.chars().count() > 200 {
            return;
        }
        // Only plain text: not inside code or an existing link.
        if c.attr.get(open..at).is_none_or(|a| a.iter().any(|a| a.link.is_some() || a.has(rich::CODE))) {
            return;
        }
        let (link, label) = match inner.split_once('|') {
            Some((target, label)) if !target.trim().is_empty() && !label.trim().is_empty() => {
                (Link::Wiki(Some(target.trim().to_owned())), label.to_owned())
            }
            Some(_) => return,
            None => (Link::Wiki(None), inner),
        };
        let attr = Attr::new_link(c.attr[open].marks, link);
        let change = rich::edit(&self.doc, key, open..at, &label, &attr);
        self.apply_typed(cx, change.text, key, open, self.sel.range.end);
    }

    /// Write the note picked from the link suggestions in place of the `[[`
    /// and the name typed after it.
    fn insert_pick(&mut self, cx: &mut Cx, pick: suggest::Pick) {
        let Focus::Field(key) = self.sel.focus else { return };
        if self.buf != self.content.text && !cx.composing {
            let before = self.sel.range.clone();
            self.commit(cx, before);
        }
        let c = &self.content;
        let n = c.len();
        let start = pick.start.saturating_sub(2).min(n);
        let mut end = self.sel.range.end.clamp(start, n);
        // Brackets already typed after the caret close this link.
        if c.text.chars().skip(end).take(2).eq("]]".chars()) {
            end += 2;
        }
        let marks = c.attr.get(start).map_or(0, |a| a.marks & !rich::CODE);
        let (link, text) = match &pick.shown {
            Some(label) => (Link::Wiki(Some(pick.insert.clone())), label),
            None => (Link::Wiki(None), &pick.insert),
        };
        let attr = Attr::new_link(marks, link);
        let change = rich::edit(&self.doc, key, start..end, text, &attr);
        self.apply_typed(cx, change.text, key, start, end);
        if pick.create {
            cx.output.create_note = Some(pick.insert);
        }
    }

    /// Open, follow or close the link suggestions after this frame's typing.
    fn track_links(&mut self, popup: &mut suggest::LinkPopup, links: Links, note: &OpenNote, rows: usize) {
        let typed = std::mem::take(&mut self.typed);
        let Focus::Field(key) = self.sel.focus else {
            popup.close();
            return;
        };
        if self.links_field != Some(key) {
            // A list opened in another line or cell doesn't follow the caret here.
            popup.reset();
            self.links_field = Some(key);
        }
        let in_code = self.sel.range.end.checked_sub(1).and_then(|i| self.content.attr.get(i)).is_some_and(|a| a.has(rich::CODE));
        if in_code || self.buf != self.content.text || !matches!(self.doc.field_kind(key), Some(FieldKind::Line | FieldKind::Cell)) {
            popup.close();
            return;
        }
        popup.track_field(&self.content.text, &note.text, &self.sel.range, typed, links, &note.rel, rows);
    }

    /// "# ", "- ", "1. ", "> " or "[ ] " typed at the start of a line gives
    /// it that style, as its own undo step.
    fn autoformat(&mut self, cx: &mut Cx, key: FieldKey, at: usize) {
        if !cx.settings.editor_format_as_you_type || self.doc.field_kind(key) != Some(FieldKind::Line) {
            return;
        }
        let Some(own) = self.doc.line(key.block).map(|p| p.style) else { return };
        let upto: String = self.content.text.chars().take(at).collect();
        let Some((style, used)) = rich::shortcut(&upto) else { return };
        let Some(style) = rich::restyled(own, style).filter(|_| used == at) else { return };
        // Not as code: `# make`.
        if self.content.attr.iter().take(at).any(|a| a.has(rich::CODE)) {
            return;
        }
        let change = rich::apply_shortcut(&self.doc, key.block, style, used);
        self.apply_typed(cx, change.text, key, 0, self.sel.range.end);
    }

    fn undo(&mut self, cx: &mut Cx, redo: bool) {
        let old = self.follows.then(|| cx.note.text.clone());
        let sel = if redo { self.history.redo(&mut cx.note.text) } else { self.history.undo(&mut cx.note.text) };
        let Some(sel) = sel else { return };
        self.pending = None;
        self.reparse(&cx.note.text);
        self.set_changed(sel);
        if let Some(old) = old {
            self.note_changes(old, &cx.note.text);
        }
        cx.output.changed = true;
        self.want_focus |= self.active;
        cx.ctx.request_repaint();
    }

    /// Record a change made to the note outside the editor's own commands
    /// (find and replace), so it can be undone like any other.
    fn replaced(&mut self, cx: &mut Cx, original: &str) {
        let before = self.sel.clone();
        self.reparse(&cx.note.text);
        let sel = self.sel.clone();
        self.set_sel(sel);
        self.history.record(original, &cx.note.text, before, self.sel.clone(), EditKind::Other, cx.now);
        cx.output.changed = true;
    }

    /// The source characters the caret covers, for the rest of the editor
    /// (the toolbar's style menu, switching modes).
    fn report(&mut self, text: &str, selection: &mut Range<usize>) {
        let key = (self.version, self.sel.clone());
        if self.reported.as_ref() == Some(&key) {
            return;
        }
        let Range { start: a, end: b } = match self.sel.focus {
            Focus::Field(k) => self.doc.offset(k, self.sel.range.start)..self.doc.offset(k, self.sel.range.end),
            Focus::Block(b) => {
                let at = self.doc.blocks.get(b).map_or(0, |b| b.range.start);
                at..at
            }
            Focus::Span(s) => s.source(&self.doc),
        };
        let chars = |s: Option<&str>| s.map_or(0, |s| s.chars().count());
        let start = chars(text.get(..a));
        *selection = start..start + chars(text.get(a..b.max(a)));
        self.reported = Some(key);
    }

    fn focus_id(&self, base: Id) -> Id {
        match self.sel.focus {
            Focus::Field(key) => base.with(key),
            Focus::Block(b) => base.with(("block", b)),
            Focus::Span(_) => base.with("span"),
        }
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Keys and events the editor itself may handle.
fn special(e: &Event, field: bool) -> bool {
    match e {
        Event::Copy | Event::Cut | Event::Paste(_) => true,
        Event::Text(_) => !field,
        Event::Key { pressed: true, key, modifiers, .. } => match key {
            Key::Enter | Key::Tab | Key::Backspace | Key::Delete => true,
            // Moving and selecting may cross into another field; on a Mac
            // Cmd+Left and Right stay in their row.
            Key::ArrowLeft | Key::ArrowRight => !(field && crate::shortcuts::MAC && modifiers.command),
            Key::ArrowUp | Key::ArrowDown => true,
            Key::Home | Key::End => !field || modifiers.command,
            Key::Z | Key::Y => modifiers.command,
            Key::A => modifiers.command || !field && modifiers.ctrl,
            Key::B | Key::E | Key::F | Key::H | Key::K | Key::N | Key::P | Key::U | Key::W => {
                !field && crate::shortcuts::MAC && modifiers.ctrl
            }
            _ => false,
        },
        _ => false,
    }
}

fn editor_shortcut(keymap: &Keymap, e: &Event, active: Active) -> Option<Shortcut> {
    let Event::Key { pressed: true, key, modifiers, .. } = e else { return None };
    keymap.resolve(Chord::from_event(*key, *modifiers)?, active).filter(|a| a.scope() == Scope::Editor)
}

/// A link's address as typed into the link editor.
fn link_for(target: &str, label: &str) -> Link {
    let t = target.trim();
    let lower = t.to_ascii_lowercase();
    if lower.contains("://") || lower.starts_with("mailto:") {
        Link::Url(commands::link_dest(t))
    } else if lower.starts_with("www.") {
        Link::Url(format!("https://{}", commands::link_dest(t)))
    } else {
        let t = t.trim_start_matches("[[").trim_end_matches("]]").replace(['|', '[', ']'], "");
        if t == label {
            Link::Wiki(None)
        } else {
            Link::Wiki(Some(t))
        }
    }
}

/// A destination typed for a picture, as Markdown: a parenthesis that
/// would end the link early (or never) is escaped, and one with spaces and
/// nothing after it goes in angle brackets, so it reads as one.
fn image_dest(typed: &str) -> String {
    let typed = typed.trim();
    let t = if parens_balanced(typed) { Cow::Borrowed(typed) } else { Cow::Owned(escape_parens(typed)) };
    let whole = links::parse_destination(&t).is_some_and(|d| d.span.end == t.len());
    if whole && !t.starts_with('<') && t.contains(char::is_whitespace) {
        format!("<{}>", t.replace('<', "%3C").replace('>', "%3E"))
    } else {
        t.into_owned()
    }
}

/// Whether every unescaped parenthesis in `s` is closed in order.
fn parens_balanced(s: &str) -> bool {
    let mut depth = 0usize;
    let mut escaped = false;
    for c in s.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return false,
            },
            _ => {}
        }
    }
    depth == 0
}

/// `s` with each unescaped parenthesis escaped.
fn escape_parens(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut escaped = false;
    for c in s.chars() {
        if !escaped && matches!(c, '(' | ')') {
            out.push('\\');
        }
        escaped = !escaped && c == '\\';
        out.push(c);
    }
    out
}

struct LinkEdit {
    key: FieldKey,
    range: Range<usize>,
    text: String,
    target: String,
    existing: bool,
    /// The destination when the link edited is a picture's: it stays one.
    image: Option<String>,
    /// What was typed couldn't be written as a picture: the form stays.
    refused: bool,
    focus: bool,
    /// Where it opens, relative to the column.
    anchor: Vec2,
}

impl Formatted {
    /// Put input queued in an earlier frame back in front of this frame's,
    /// before anything else looks at the keys.
    pub(super) fn replay(&mut self, ui: &egui::Ui) {
        if !self.deferred.is_empty() {
            let deferred = &mut self.deferred;
            ui.input_mut(|input| {
                input.events.splice(0..0, deferred.drain(..));
            });
        }
    }

    /// Take the frame's first command event, if nothing typed before it is
    /// still waiting, with its index. The next command and everything after
    /// it wait for the next frame; plain typing after this one stays, and
    /// goes to whichever field holds the caret once the command has run.
    fn pick(
        &mut self,
        ui: &egui::Ui,
        keymap: &Keymap,
        active: Active,
        suggestions: &suggest::LinkPopup,
    ) -> Option<(usize, Event, Option<Shortcut>)> {
        let field = matches!(self.sel.focus, Focus::Field(_));
        let (os, windows) = (ui.ctx().os(), self.buf.contains('\r'));
        let room = self.room(ui);
        let deferred = &mut self.deferred;
        let picked = ui.input_mut(|input| {
            if !deferred.is_empty() {
                input.events.splice(0..0, deferred.drain(..));
            }
            // The first event that has to come first in its frame.
            let next = |events: &[Event], mut room: Room, edited: bool| {
                let command = events.iter().position(|e| {
                    let own = room.takes(e);
                    special(e, field) && !own || suggestions.takes(e) || editor_shortcut(keymap, e, active).is_some()
                });
                let stranded = windows.then(|| line_endings::stranded(events, edited, os)).flatten();
                command.into_iter().chain(stranded).min()
            };
            let k = next(&input.events, room, false)?;
            if input.events[..k].iter().any(may_change_text_or_selection) {
                *deferred = input.events.split_off(k);
                return None;
            }
            let event = input.events.remove(k);
            let edited = line_endings::char_move(&event, os).is_none();
            if let Some(next) = next(&input.events[k..], Room::default(), edited) {
                *deferred = input.events.split_off(k + next);
            }
            let shortcut = editor_shortcut(keymap, &event, active);
            Some((k, event, shortcut))
        });
        if !self.deferred.is_empty() {
            ui.ctx().request_repaint();
        }
        picked
    }

    /// Text typed after a command that left the caret where no field takes it
    /// (a picture) waits for the next frame, which handles it.
    fn wait_for_field(&mut self, ui: &egui::Ui, from: usize) {
        if matches!(self.sel.focus, Focus::Field(_)) {
            return;
        }
        let later = ui.input_mut(|input| {
            let text = input.events.iter().skip(from).position(|e| matches!(e, Event::Text(_)))?;
            Some(input.events.split_off(from + text))
        });
        if let Some(later) = later {
            self.deferred.splice(0..0, later);
            ui.ctx().request_repaint();
        }
    }

    /// Handle one command event; `false` hands it to the `TextEdit`.
    fn handle(&mut self, event: &Event, cx: &mut Cx) -> bool {
        match event {
            Event::Copy | Event::Cut => {
                if let Some((text, markdown)) = self.copied() {
                    cx.pastes.copied(&text, markdown);
                    cx.ctx.copy_text(text);
                    if matches!(event, Event::Cut) {
                        self.delete_selection(cx);
                    }
                }
                true
            }
            Event::Paste(s) => {
                let plain = cx.pastes.next_is_plain(cx.settings.editor_paste_plain);
                let fits = |replaced: usize| has_room(&cx.note.text, replaced, s.len());
                if !fits(0) && !fits(self.copied().map_or(0, |(text, _)| text.len())) {
                    cx.output.too_large = true;
                } else if plain {
                    let text = cx.pastes.plain(s);
                    self.paste(cx, &text, true);
                } else {
                    self.paste(cx, s, false);
                }
                true
            }
            Event::Text(t) => {
                match self.sel.focus {
                    Focus::Block(b) => {
                        let c = rich::insert_line(&self.doc, b, true, t);
                        self.apply(cx, c.text, c.caret, EditKind::Other);
                    }
                    Focus::Span(_) => {
                        // The text then goes to the field left.
                        self.type_over(cx);
                        return false;
                    }
                    Focus::Field(_) => return false,
                }
                true
            }
            Event::Key { key, modifiers, .. } => {
                if modifiers.command {
                    match key {
                        Key::Z => {
                            self.undo(cx, modifiers.shift);
                            return true;
                        }
                        Key::Y => {
                            self.undo(cx, true);
                            return true;
                        }
                        Key::A => {
                            self.select_all(cx.settings.editor_select_line_first);
                            return true;
                        }
                        _ => {}
                    }
                }
                let moves = matches!(key, Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown | Key::Home | Key::End);
                if modifiers.shift && moves {
                    return self.extend(cx.ctx.os(), *key, *modifiers);
                }
                let to_end = matches!(key, Key::ArrowDown | Key::End);
                if selection::doc_edge(*key, *modifiers) {
                    let last = self.doc.blocks.len().saturating_sub(1);
                    let sel = if to_end { self.enter_block(last, true, None) } else { self.enter_block(0, false, None) };
                    self.set_sel(sel);
                    return true;
                }
                match self.sel.focus {
                    Focus::Field(k) => self.field_key(cx, k, *key, *modifiers),
                    Focus::Block(b) => self.block_key(cx, b, *key),
                    Focus::Span(s) => self.span_key(cx, s, *key, *modifiers),
                }
            }
            _ => false,
        }
    }

    fn field_key(&mut self, cx: &mut Cx, key: FieldKey, k: Key, m: Modifiers) -> bool {
        let kind = self.doc.field_kind(key);
        let n = self.content.len();
        let r = self.sel.range.clone();
        let at = r.end;
        let collapsed = r.is_empty();
        match (k, kind) {
            (Key::Enter, Some(FieldKind::Literal)) => {
                if m.shift || m.command {
                    self.leave_below(cx, key.block);
                } else if let Some(kept) = code::leaves(&self.content.text, at).filter(|_| collapsed) {
                    self.leave_code(cx, key, kept);
                } else {
                    // The note's own line break (a text box would put in \n).
                    let nl = self.doc.newline;
                    let quotes = self.code_quotes(key.block);
                    self.edit_code(cx, key, |code, sel, unit, language| code::enter(code, sel, nl, unit, language, quotes));
                }
            }
            (Key::Tab, Some(FieldKind::Literal)) => self.indent_code(cx, key, m.shift),
            (Key::Backspace, Some(FieldKind::Literal)) if collapsed && at > 0 && m.is_none() => {
                let quotes = self.code_quotes(key.block);
                let unit = code::unit(&cx.settings.code_blocks, self.code_language(key.block), &self.content.text, quotes);
                let off = code::backspace(&self.content.text, at, unit, quotes);
                if off <= 1 {
                    return false;
                }
                let c = rich::edit(&self.doc, key, at - off..at, "", &Attr::default());
                self.apply(cx, c.text, c.caret, EditKind::Other);
            }
            (Key::Enter, Some(FieldKind::Line)) => {
                let fence = collapsed && at == n && self.content.text.trim() == "```";
                let mut c = rich::split(&self.doc, key, r, cx.settings.editor_continue_lists);
                if fence {
                    // A code block typed without a language gets the one new
                    // blocks have.
                    let info = code::new_info(&cx.settings.code_blocks, &self.doc.src, self.doc.blocks[key.block].range.start);
                    c.text = rich::set_code_info(&Doc::parse(&c.text), key.block, &info).unwrap_or(c.text);
                }
                self.apply(cx, c.text, c.caret, EditKind::Other);
                self.fill_new_equation(cx);
            }
            (Key::Enter, Some(FieldKind::Cell)) => self.cell_down(cx, key),
            (Key::Tab, Some(FieldKind::Cell)) => {
                if m.shift {
                    self.cell_prev(key);
                } else {
                    self.cell_next(cx, key);
                }
            }
            (Key::Tab, Some(FieldKind::Line)) => {
                if self.doc.line(key.block).is_none_or(|p| p.style.list.is_none()) {
                    return false;
                }
                let op = if m.shift { commands::Lines::Outdent } else { commands::Lines::Indent };
                self.line_op(cx, op);
            }
            (Key::Backspace, Some(FieldKind::Line)) if collapsed && at == 0 => {
                match rich::backspace_at_start(&self.doc, key.block) {
                    Back::Edit(c) => self.apply(cx, c.text, c.caret, EditKind::Other),
                    Back::Move(c) => {
                        let sel = self.resolve(c);
                        self.set_sel(sel);
                    }
                    Back::Nothing => {}
                }
            }
            (Key::Backspace, Some(FieldKind::Literal)) if collapsed && at == 0 && n == 0 => {
                // An empty code block goes away, leaving an empty line.
                let range = self.doc.blocks[key.block].range.clone();
                let text = format!("{}{}", &self.doc.src[..range.start], &self.doc.src[range.end..]);
                self.apply(cx, text, Caret::Source(range.start), EditKind::Other);
            }
            (Key::Delete, Some(FieldKind::Line)) if collapsed && at == n => match rich::delete_at_end(&self.doc, key.block) {
                Back::Edit(c) => self.apply(cx, c.text, c.caret, EditKind::Other),
                Back::Move(c) => {
                    let sel = self.resolve(c);
                    self.set_sel(sel);
                }
                Back::Nothing => {}
            },
            // Word by word too, but Cmd+Left on a Mac stays in its row.
            (Key::ArrowLeft, _) if collapsed && at == 0 && !(crate::shortcuts::MAC && m.command) => self.move_back(key),
            (Key::ArrowRight, _) if collapsed && at == n && !(crate::shortcuts::MAC && m.command) => self.move_forward(key),
            (Key::ArrowUp, _) if self.on_edge_row(key, at, false) => self.move_up(cx, key, at),
            (Key::ArrowDown, _) if self.on_edge_row(key, at, true) => self.move_down(cx, key, at),
            _ => return false,
        }
        true
    }

    /// Whether caret position `at` is on the field's first (or last) row.
    fn on_edge_row(&self, key: FieldKey, at: usize, last: bool) -> bool {
        let Some(g) = self.focused_galley(key) else { return true };
        let row = g.layout_from_cursor(CCursor::new(at)).row;
        if last {
            row + 1 >= g.rows.len()
        } else {
            row == 0
        }
    }

    fn move_back(&mut self, key: FieldKey) {
        let sel = if key.col > 0 || key.row > 0 && self.doc.field_kind(key) == Some(FieldKind::Cell) {
            let cols = self.doc.table(key.block).map_or(1, |t| t.cols);
            let prev = if key.col > 0 { FieldKey { col: key.col - 1, ..key } } else { FieldKey { row: key.row - 1, col: cols - 1, ..key } };
            Sel::caret(prev, self.field_len(prev))
        } else if key.block > 0 {
            self.enter_block(key.block - 1, true, None)
        } else {
            return;
        };
        self.set_sel(sel);
    }

    fn move_forward(&mut self, key: FieldKey) {
        if let Some(t) = self.doc.table(key.block) {
            let next = if key.col + 1 < t.cols {
                Some(FieldKey { col: key.col + 1, ..key })
            } else if key.row + 1 < t.rows.len() {
                Some(FieldKey { row: key.row + 1, col: 0, ..key })
            } else {
                None
            };
            if let Some(next) = next {
                self.set_sel(Sel::caret(next, 0));
                return;
            }
        }
        if key.block + 1 < self.doc.blocks.len() {
            let sel = self.enter_block(key.block + 1, false, None);
            self.set_sel(sel);
        }
    }

    fn move_up(&mut self, cx: &mut Cx, key: FieldKey, at: usize) {
        let x = self.goal_x.or_else(|| self.caret_x(key, at));
        let sel = if self.doc.field_kind(key) == Some(FieldKind::Cell) && key.row > 0 {
            let up = FieldKey { row: key.row - 1, ..key };
            Sel::caret(up, x.map_or(0, |x| self.caret_at_x(up, x, true)))
        } else if key.block > 0 {
            self.enter_block(key.block - 1, true, x)
        } else if at == 0 && self.doc.field_kind(key) != Some(FieldKind::Line) {
            // Above a table or code block that starts the note: a new line,
            // as there is one below one that ends it.
            let c = rich::insert_line(&self.doc, key.block, false, "");
            self.apply(cx, c.text, c.caret, EditKind::Other);
            return;
        } else {
            Sel::caret(key, 0)
        };
        self.set_sel(sel);
        self.goal_x = x;
    }

    fn move_down(&mut self, cx: &mut Cx, key: FieldKey, at: usize) {
        let x = self.goal_x.or_else(|| self.caret_x(key, at));
        let rows = self.doc.table(key.block).map_or(0, |t| t.rows.len());
        let sel = if self.doc.field_kind(key) == Some(FieldKind::Cell) && key.row + 1 < rows {
            let down = FieldKey { row: key.row + 1, ..key };
            Sel::caret(down, x.map_or(0, |x| self.caret_at_x(down, x, false)))
        } else if key.block + 1 < self.doc.blocks.len() {
            self.enter_block(key.block + 1, false, x)
        } else if self.doc.field_kind(key) == Some(FieldKind::Line) {
            Sel::caret(key, self.content.len())
        } else {
            // Below a table or code block at the end: a new line to type in.
            self.leave_below(cx, key.block);
            return;
        };
        self.set_sel(sel);
        self.goal_x = x;
    }

    /// Move to the line after `block`, adding an empty one unless one is
    /// already there.
    fn leave_below(&mut self, cx: &mut Cx, block: usize) {
        let next = block + 1;
        let empty_next = self
            .doc
            .line(next)
            .is_some_and(|p| p.style == LineStyle::default() && p.content.is_empty());
        if empty_next {
            self.set_sel(Sel::caret(FieldKey::body(next), 0));
        } else {
            let c = rich::insert_line(&self.doc, block, true, "");
            self.apply(cx, c.text, c.caret, EditKind::Other);
        }
    }

    /// The language of code block `block`, if it is one of ours.
    fn code_language(&self, block: usize) -> Option<&'static Language> {
        let b = self.doc.blocks.get(block)?;
        match &b.kind {
            Kind::Code(c) => syntax::of_block(&c.lang),
            Kind::Raw => syntax::of_block(markdown::fence_info(self.doc.src.get(b.range.clone())?.lines().next()?)),
            _ => None,
        }
    }

    /// `code`, the text of code block `block`, as it is copied: without the
    /// indentation of the list item it is in.
    fn code_alone(&self, block: usize, code: &str) -> String {
        let fence = self.doc.blocks.get(block).and_then(|b| self.doc.src.get(b.range.clone())).unwrap_or_default();
        let ws = &fence[..fence.len() - fence.trim_start_matches([' ', '\t']).len()];
        let column = markdown::lists::columns(ws);
        code.split('\n').map(|line| markdown::code_line(line, 0, column)).collect::<Vec<_>>().join("\n")
    }

    /// How many block quotes the code of `block`, the one being edited, is in.
    /// Quoted code is edited as its source, markers and fences included.
    fn code_quotes(&self, block: usize) -> u8 {
        let raw = matches!(self.doc.blocks.get(block).map(|b| &b.kind), Some(Kind::Raw));
        if raw { markdown::quote_prefix(&self.content.text).0 } else { 0 }
    }

    /// Change the code in `key`, which holds the caret. `edit` gets the code,
    /// the selection, one level of indentation and the language, and returns
    /// the selection it leaves.
    fn edit_code(
        &mut self,
        cx: &mut Cx,
        key: FieldKey,
        edit: impl FnOnce(&mut String, Range<usize>, &'static str, Option<&'static Language>) -> Range<usize>,
    ) {
        let language = self.code_language(key.block);
        let mut code = self.content.text.clone();
        let unit = code::unit(&cx.settings.code_blocks, language, &code, self.code_quotes(key.block));
        let sel = edit(&mut code, self.sel.range.clone(), unit, language);
        if code != self.content.text {
            let text = self.doc.replace_field(key, &code);
            let start = self.doc.field_range(key).map_or(0, |r| r.start);
            let caret = Caret::Source(start + rich::byte_of(&code, sel.end));
            // After the fence that ends quoted code, a new line isn't in it.
            let after = |s: &Self| if sel.end <= s.field_len(key) { Sel::field(key, sel) } else { s.resolve(caret) };
            self.apply_with(cx, text, self.sel.clone(), after, EditKind::Other);
        }
    }

    fn indent_code(&mut self, cx: &mut Cx, key: FieldKey, less: bool) {
        let body = if self.code_quotes(key.block) == 0 {
            code::Body::all(&self.content.text)
        } else {
            let at = rich::byte_of(&self.content.text, self.sel.range.start);
            let Some((_, body)) = markdown::code_at(&self.content.text, at) else { return };
            body
        };
        self.edit_code(cx, key, |code, sel, unit, _| if less { code::shift(code, sel, unit, &body, true) } else { code::tab(code, sel, unit, &body) });
    }

    /// Enter on a second blank line at the end of code: go on below the
    /// block, which keeps the first `kept` bytes of its code.
    fn leave_code(&mut self, cx: &mut Cx, key: FieldKey, kept: usize) {
        let text = self.doc.replace_field(key, self.content.text.get(..kept).unwrap_or(""));
        let doc = Doc::parse(&text);
        let c = if doc.line(key.block + 1).is_some_and(|p| p.style == LineStyle::default() && p.content.is_empty()) {
            rich::Change { text, caret: Caret::Field(FieldKey::body(key.block + 1), 0) }
        } else {
            rich::insert_line(&doc, key.block, true, "")
        };
        self.apply(cx, c.text, c.caret, EditKind::Other);
    }

    fn cell_down(&mut self, cx: &mut Cx, key: FieldKey) {
        let rows = self.doc.table(key.block).map_or(0, |t| t.rows.len());
        if key.row + 1 < rows {
            let down = FieldKey { row: key.row + 1, ..key };
            self.set_sel(Sel::caret(down, self.field_len(down)));
        } else {
            self.leave_below(cx, key.block);
        }
    }

    /// Tab: the next cell with its text selected; a new row after the last.
    fn cell_next(&mut self, cx: &mut Cx, key: FieldKey) {
        let Some(t) = self.doc.table(key.block) else { return };
        let (rows, cols) = (t.rows.len(), t.cols);
        let next = if key.col + 1 < cols {
            FieldKey { col: key.col + 1, ..key }
        } else if key.row + 1 < rows {
            FieldKey { row: key.row + 1, col: 0, ..key }
        } else {
            if let Some(c) = rich::table_op(&self.doc, key.block, TableOp::InsertRow(rows)) {
                self.apply(cx, c.text, c.caret, EditKind::Other);
            }
            return;
        };
        let n = self.field_len(next);
        self.set_sel(Sel::field(next, 0..n));
    }

    fn cell_prev(&mut self, key: FieldKey) {
        let cols = self.doc.table(key.block).map_or(1, |t| t.cols);
        let prev = if key.col > 0 {
            FieldKey { col: key.col - 1, ..key }
        } else if key.row > 0 {
            FieldKey { row: key.row - 1, col: cols - 1, ..key }
        } else {
            return;
        };
        let n = self.field_len(prev);
        self.set_sel(Sel::field(prev, 0..n));
    }

    fn block_key(&mut self, cx: &mut Cx, b: usize, k: Key) -> bool {
        match k {
            Key::ArrowUp | Key::ArrowLeft => {
                if b > 0 {
                    let sel = self.enter_block(b - 1, true, None);
                    self.set_sel(sel);
                }
            }
            Key::ArrowDown | Key::ArrowRight => {
                if b + 1 < self.doc.blocks.len() {
                    let sel = self.enter_block(b + 1, false, None);
                    self.set_sel(sel);
                } else {
                    self.leave_below(cx, b);
                }
            }
            Key::Enter if rich::equation_of(&self.doc, b).is_some() => self.edit_equation(cx, FieldKey::body(b), None),
            Key::Enter => {
                let c = rich::insert_line(&self.doc, b, true, "");
                self.apply(cx, c.text, c.caret, EditKind::Other);
            }
            Key::Backspace | Key::Delete => {
                let c = rich::remove_block(&self.doc, b);
                self.apply(cx, c.text, c.caret, EditKind::Other);
            }
            _ => return false,
        }
        true
    }

    /// What a copy puts on the clipboard, and whether it is Markdown.
    fn copied(&self) -> Option<(String, bool)> {
        match self.sel.focus {
            Focus::Field(key) => Some(self.sel.range.clone()).filter(|r| !r.is_empty()).map(|r| rich::copy_text(&self.doc, key, r)),
            Focus::Block(b) => self.doc.blocks.get(b).map(|blk| (self.doc.src[blk.range.clone()].to_owned(), true)),
            Focus::Span(s) => Some((rich::copy_span(&self.doc, &s), true)),
        }
    }

    fn delete_selection(&mut self, cx: &mut Cx) {
        self.delete(cx, EditKind::Other);
    }

    fn delete(&mut self, cx: &mut Cx, kind: EditKind) {
        let c = match self.sel.focus {
            Focus::Field(key) => return self.cut(cx, key, self.sel.range.clone(), kind),
            Focus::Block(b) => rich::remove_block(&self.doc, b),
            Focus::Span(s) => rich::delete_span(&self.doc, &s),
        };
        self.apply(cx, c.text, c.caret, kind);
    }

    /// Paste over the selection: `plain` as the text it is, else with the
    /// formatting it was copied with, or read as Markdown when it has none.
    fn paste(&mut self, cx: &mut Cx, pasted: &str, plain: bool) {
        if pasted.is_empty() {
            return;
        }
        let url = pasted.trim();
        if let Some((key, range)) = self.linkable().filter(|(_, range)| !plain && !range.is_empty() && commands::is_web_url(url)) {
            // A web address pasted over selected text links it.
            let c = rich::set_link(&self.doc, key, range, Some(Link::Url(commands::link_dest(url))), "");
            let sel = self.sel.clone();
            self.apply_sel(cx, c.text, sel, EditKind::Other);
            return;
        }
        let key = match self.sel.focus {
            Focus::Field(key) => key,
            Focus::Block(b) => {
                // On a line of its own after a picture or divider.
                let c = rich::insert_line(&self.doc, b, true, "");
                return self.paste_after(cx, c, pasted, plain);
            }
            Focus::Span(s) => {
                let c = rich::delete_span(&self.doc, &s);
                return self.paste_after(cx, c, pasted, plain);
            }
        };
        let doc = &self.doc;
        let range = self.sel.range.clone();
        let kind = doc.field_kind(key);
        let fits = |c: &rich::Change| c.text.len() <= cx.note.text.len() || has_room(&c.text, 0, 0);
        let c = if kind == Some(FieldKind::Literal) {
            rich::edit(doc, key, range, &lines::with_newlines(pasted, doc.newline), &Attr::default())
        } else if plain {
            if let Some(next) = self.pending.as_ref().filter(|_| !pasted.contains(['\r', '\n'])) {
                self.typing(key, range, pasted, Some(next))
            } else {
                let attr = self.style().map_or_else(|| typing_attr(&self.content, &range), |marks| styled(&self.content, marks, range.start));
                insert::plain(doc, key, range, pasted, &attr, cx.settings.editor_continue_lists)
            }
        } else if let Some(c) = clipboard::html(pasted)
            .and_then(|html| from_html::markdown(&html, pasted, kind == Some(FieldKind::Cell)))
            .map(|markdown| insert::formatted(doc, key, range.clone(), &markdown))
            .filter(fits)
        {
            c
        } else if self.style().is_some() && range.start > 0 {
            // It doesn't go on in the styles before it.
            let pasted = insert::going_on(doc, key, pasted);
            if pasted.contains('\n') {
                insert::formatted(doc, key, range, &pasted)
            } else if rich::unstyled(&pasted) {
                self.typing(key, range, &pasted, self.pending.as_ref())
            } else {
                insert::inline(doc, key, range, &pasted)
            }
        } else {
            rich::paste_items(doc, key, range.clone(), pasted).unwrap_or_else(|| rich::paste(doc, key, range, pasted))
        };
        if !fits(&c) {
            cx.output.too_large = true;
            return;
        }
        self.apply_kept(cx, c);
    }

    /// Paste into the place `room` makes, as one step. A paste that doesn't
    /// fit takes `room` back too.
    fn paste_after(&mut self, cx: &mut Cx, room: rich::Change, pasted: &str, plain: bool) {
        let before = self.version;
        self.one_step(cx, |f, cx| {
            f.apply(cx, room.text, room.caret, EditKind::Other);
            f.paste(cx, pasted, plain);
        });
        if cx.output.too_large && self.version != before {
            self.undo(cx, false);
            self.history.forget_undone();
        }
    }

    /// A heading, list or indent change to the lines selected, through the
    /// same commands source editing uses. The lines' text doesn't move, so
    /// neither does the selection.
    fn line_op(&mut self, cx: &mut Cx, op: commands::Lines) {
        let Some(r) = self.selected_lines() else { return };
        let mut text = cx.note.text.clone();
        let chars = |s: Option<&str>| s.map_or(0, |s| s.chars().count());
        let start = chars(text.get(..r.start));
        let sel = start..start + chars(text.get(r.start..r.end.max(r.start)));
        let after = commands::format_lines(&mut text, sel, op);
        let before = self.sel.clone();
        let (blocks, back) = (self.doc.blocks.len(), before.head() < before.anchor());
        let kept = before.clone();
        let sel = move |f: &Self| {
            if f.doc.blocks.len() == blocks || matches!(kept.focus, Focus::Span(Span { all: true, .. })) {
                return kept;
            }
            // Lines without their markers became a table or a block of code.
            let spot = |at: usize| f.resolve(Caret::Source(commands::byte_at(&f.doc.src, at))).head();
            let (start, end) = (spot(after.start), spot(after.end));
            if back { f.spanned(end, start) } else { f.spanned(start, end) }
        };
        self.apply_with(cx, text, before, sel, EditKind::Other);
    }

    /// Clear or paint the formatting of what is selected, or of the word
    /// around the caret, else of the next characters typed; the mouse
    /// (`click`) reaches a word it touches, and only that.
    fn restyle(&mut self, cx: &mut Cx, how: Restyle, click: bool) -> bool {
        if matches!(self.sel.focus, Focus::Block(_)) {
            return false;
        }
        let span = self.sel.span();
        let target = Target::of(&self.doc, &span, click);
        let on_lines = self.doc.line(span.head.key.block).is_some() || span.cells().is_none();
        let lines = how.lines(target.whole).filter(|_| on_lines);
        self.one_step(cx, |f, cx| {
            f.edit_fields(cx, &target.fields, |doc, key, range| how.field(doc, key, range));
            if let Some(op) = lines {
                f.line_op(cx, op);
            }
        });
        let changed = lines.is_some() || !target.fields.is_empty();
        if span.anchor == span.head && !click {
            self.pending = target.fields.is_empty().then(|| Next::new(how.marks(), span.head.at, true));
        }
        changed
    }

    /// A toolbar command or formatting shortcut.
    fn format(&mut self, cx: &mut Cx, action: Action) {
        // With nothing selected, the look of what is typed next.
        let pick = || {
            let look = look::pick(&self.doc, &self.sel.span())?;
            Some(self.style().map_or(look, |marks| look.with_marks(marks)))
        };
        if let Some(how) = restyling(action, cx.painter, cx.settings, pick) {
            let click = action == Action::Paint;
            if self.restyle(cx, how, click) && click {
                cx.painter.painted();
            }
            self.want_focus = true;
            return;
        }
        // The line or cell to act on, and whether it is (or they are) lines.
        let (key, line) = match self.sel.focus {
            Focus::Field(key) => (key, self.doc.field_kind(key) == Some(FieldKind::Line)),
            Focus::Block(_) => {
                if action == Action::Tool(Tool::Math) {
                    self.equation_tool(cx);
                }
                return;
            }
            Focus::Span(s) => (FieldKey::body(*s.blocks().end()), s.cells().is_none()),
        };
        self.want_focus = true;
        match action {
            Action::Heading(level) if line => self.line_op(cx, commands::Lines::Heading(level.min(6))),
            Action::Case(case) => self.change_case(cx, case),
            Action::Make(list) if line => self.line_op(cx, commands::Lines::Make(list)),
            Action::Tool(tool) if !crate::notes::format::Format::Markdown.allows(tool) => {}
            Action::Tool(tool) => match tool {
                Tool::Bold => self.toggle_mark(cx, rich::BOLD),
                Tool::Italic => self.toggle_mark(cx, rich::ITALIC),
                Tool::Strikethrough => self.toggle_mark(cx, rich::STRIKE),
                Tool::Code => self.toggle_mark(cx, rich::CODE),
                Tool::Highlight => self.toggle_mark(cx, rich::MARK),
                Tool::Bullets if line => self.line_op(cx, commands::Lines::List(List::Bullet)),
                Tool::Numbers if line => self.line_op(cx, commands::Lines::List(List::Number)),
                Tool::Checklist if line => self.line_op(cx, commands::Lines::List(List::Task)),
                Tool::Quote if line => self.line_op(cx, commands::Lines::List(List::Quote)),
                Tool::Indent if line => self.line_op(cx, commands::Lines::Indent),
                Tool::Outdent if line => self.line_op(cx, commands::Lines::Outdent),
                Tool::Indent | Tool::Outdent if matches!(self.sel.focus, Focus::Field(k) if self.doc.field_kind(k) == Some(FieldKind::Literal)) => {
                    self.indent_code(cx, key, tool == Tool::Outdent);
                }
                Tool::Sort if line => self.sort_lines(cx),
                Tool::Link => self.open_link_editor(),
                // After the last line selected.
                Tool::Table => self.insert_block(cx, key, super::MD_TABLE),
                Tool::CodeBlock => self.code_block(cx, key),
                Tool::Divider => self.insert_block(cx, key, "---"),
                Tool::Math => self.equation_tool(cx),
                Tool::Date => self.insert_text(cx, &crate::model::today().format("%b %-d, %Y").to_string()),
                Tool::Time => self.insert_text(cx, &crate::widgets::written_time(crate::model::now().time())),
                // Menus (Style, Case) send their own actions; comments aren't
                // Markdown's.
                _ => {}
            },
            // Tab in a field is handled as a key; headings and lists only style lines.
            Action::Heading(_) | Action::Make(_) | Action::Tab => {}
            // The painter's (see `restyling`).
            Action::KeepPainting | Action::Paint | Action::CopyFormatting | Action::PasteFormatting => {}
        }
    }

    /// Bold, italic and the like: on the selection, the word around the
    /// caret, or else the next characters typed.
    fn toggle_mark(&mut self, cx: &mut Cx, mark: u8) {
        let Focus::Field(key) = self.sel.focus else {
            // Off only when all of it has the style; code and lines without
            // text don't count.
            let mut on = false;
            let mut fields = self.selected();
            fields.retain(|(key, range)| {
                let styled = matches!(self.doc.field_kind(*key), Some(FieldKind::Line | FieldKind::Cell));
                let part = if styled { self.doc.rich(*key).content.slice(range.clone()) } else { Content::default() };
                let some = !part.text.trim().is_empty();
                on |= some && !part.all_have(0..part.len(), mark);
                some
            });
            self.edit_fields(cx, &fields, |doc, key, range| rich::set_mark(doc, key, range, mark, on));
            return;
        };
        if !matches!(self.doc.field_kind(key), Some(FieldKind::Line | FieldKind::Cell)) {
            return;
        }
        let range = self.sel.range.clone();
        let word = cx.settings.editor_format_word && self.style().is_none();
        let target = if !range.is_empty() { Some(range.clone()) } else if word { word_at(&self.content.text, range.start) } else { None };
        let Some(target) = target else {
            let marks = self.style().unwrap_or_else(|| self.content.inherit(range.start).marks);
            self.pending = Some(Next::new(marks ^ mark, range.start, true));
            return;
        };
        let on = !self.content.all_have(target.clone(), mark);
        let c = rich::set_mark(&self.doc, key, target, mark, on);
        self.apply_sel(cx, c.text, Sel::field(key, range), EditKind::Other);
    }

    /// Change the case of the selection, or of the word around the caret,
    /// keeping its styles.
    fn change_case(&mut self, cx: &mut Cx, case: Case) {
        let Focus::Field(key) = self.sel.focus else {
            self.edit_selected(cx, |doc, key, range| {
                let new = case.apply(&doc.rich(key).content.slice(range.clone()).text);
                rich::set_text(doc, key, range, &new)
            });
            return;
        };
        let range = self.sel.range.clone();
        let target = if range.is_empty() { word_at(&self.content.text, range.start) } else { Some(range.clone()) };
        let Some(target) = target else { return };
        let old = self.content.slice(target.clone()).text;
        let new = case.apply(&old);
        if new == old {
            return;
        }
        let same_length = new.chars().count() == target.len();
        let c = rich::set_text(&self.doc, key, target, &new);
        if same_length {
            self.apply_sel(cx, c.text, Sel::field(key, range), EditKind::Other);
        } else {
            self.apply(cx, c.text, c.caret, EditKind::Other);
        }
    }

    /// Type `text` over the selection, styled like the text around it.
    fn insert_text(&mut self, cx: &mut Cx, text: &str) {
        if matches!(self.sel.focus, Focus::Span(_)) {
            self.one_step(cx, |f, cx| {
                f.delete_selection(cx);
                f.insert_text(cx, text);
            });
            return;
        }
        let Focus::Field(key) = self.sel.focus else { return };
        let c = self.typing(key, self.sel.range.clone(), text, self.pending.as_ref());
        self.apply_kept(cx, c);
    }

    /// Apply text put in at the caret. A style turned on for what is typed
    /// next stays on after it, on the same line.
    fn apply_kept(&mut self, cx: &mut Cx, c: rich::Change) {
        let (next, focus) = (self.pending.take(), self.sel.focus);
        self.apply(cx, c.text, c.caret, EditKind::Other);
        if self.sel.focus == focus {
            let caret = self.sel.range.end;
            let space = caret.checked_sub(1).and_then(|i| self.content.text.chars().nth(i)).is_none_or(char::is_whitespace);
            self.pending = next.filter(|next| next.chosen).map(|next| Next { from: caret, back: next.back && !space, name: None, ..next });
        }
    }

    /// Sort the lines around the caret's line that look like it (a list's
    /// items, a paragraph's lines), or those of them selected, by the text they show, in natural order
    /// ignoring letter case; lines already in that order are sorted the
    /// other way round. Each item keeps its own marker and checkbox, a
    /// numbered list keeps its numbers in place, and the caret stays with
    /// its line.
    fn sort_lines(&mut self, cx: &mut Cx) {
        let doc = &self.doc;
        let (key, within) = match self.sel.focus {
            Focus::Field(key) => (key, 0..=doc.blocks.len().saturating_sub(1)),
            Focus::Block(_) => return,
            Focus::Span(s) => {
                let lines = self.covered(&s);
                let Some(first) = lines.clone().find(|&b| doc.line(b).is_some_and(|p| !p.content.is_empty())) else { return };
                (FieldKey::body(first), lines)
            }
        };
        let Some(style) = doc.line(key.block).map(|p| p.style) else { return };
        let like = |b: usize| {
            doc.line(b).is_some_and(|p| {
                !p.content.is_empty() && p.style.heading == style.heading && p.style.list == style.list && p.style.indent == style.indent
            })
        };
        // Neighbouring lines, with only a line break between them.
        let joined = |b: usize| {
            let (Some(a), Some(n)) = (doc.blocks.get(b), doc.blocks.get(b + 1)) else { return false };
            doc.src.get(a.range.end..n.range.start).is_some_and(|gap| gap == "\n" || gap == "\r\n")
        };
        if !like(key.block) {
            return;
        }
        let mut first = key.block;
        while first > *within.start() && like(first - 1) && joined(first - 1) {
            first -= 1;
        }
        let mut last = key.block;
        while last < *within.end() && like(last + 1) && joined(last) {
            last += 1;
        }
        if first == last {
            return;
        }
        // Each line: its hidden prefix, the rest of its source, and the text
        // it shows.
        let mut items = Vec::with_capacity(last - first + 1);
        for b in first..=last {
            let blk = &doc.blocks[b];
            let Kind::Text(parts) = &blk.kind else { return };
            let (Some(prefix), Some(rest)) = (doc.src.get(blk.range.start..parts.content.start), doc.src.get(parts.content.start..blk.range.end))
            else {
                return;
            };
            items.push((prefix, rest, doc.rich(FieldKey::body(b)).content.text));
        }
        let order = |a: &usize, b: &usize| {
            let (x, y) = (&items[*a].2, &items[*b].2);
            crate::notes::lines::natural_cmp(x, y).then_with(|| x.cmp(y))
        };
        let mut sorted: Vec<usize> = (0..items.len()).collect();
        if sorted.is_sorted_by(|a, b| order(a, b) != std::cmp::Ordering::Greater) {
            sorted.sort_by(|a, b| order(b, a));
        } else {
            sorted.sort_by(order);
        }
        let numbered = style.list == Some(List::Number);
        let mut out = String::with_capacity(doc.blocks[last].range.end - doc.blocks[first].range.start);
        for (at, &from) in sorted.iter().enumerate() {
            if at > 0 {
                let gap = &doc.src[doc.blocks[first + at - 1].range.end..doc.blocks[first + at].range.start];
                out.push_str(gap);
            }
            let (prefix, rest, _) = &items[from];
            if numbered {
                // The number stays where it was; the checkbox moves.
                let here = items[at].0;
                out.push_str(&here[..number_len(here)]);
                out.push_str(&prefix[number_len(prefix)..]);
            } else {
                out.push_str(prefix);
            }
            out.push_str(rest);
        }
        let range = doc.blocks[first].range.start..doc.blocks[last].range.end;
        let mut text = doc.src.clone();
        text.replace_range(range, &out);
        if matches!(self.sel.focus, Focus::Span(_)) {
            // The lines sorted, all of them.
            let to = (FieldKey::body(first), FieldKey::body(last));
            let sel = |f: &Self| f.spanned(Spot::new(to.0, 0), Spot::new(to.1, usize::MAX));
            self.apply_with(cx, text, self.sel.clone(), sel, EditKind::Other);
            return;
        }
        let moved = sorted.iter().position(|&i| first + i == key.block).unwrap_or(0);
        let r = self.sel.range.clone();
        self.apply_sel(cx, text, Sel::field(FieldKey::body(first + moved), r), EditKind::Other);
    }

    /// Put the selected lines in a code block or, with nothing selected (or
    /// only code), insert an empty one.
    fn code_block(&mut self, cx: &mut Cx, key: FieldKey) {
        let blocks = match self.sel.focus {
            Focus::Field(k) => (self.doc.field_kind(k) == Some(FieldKind::Line) && !self.sel.range.is_empty()).then_some(k.block..=k.block),
            _ => self.selected_lines().map(|r| {
                let last = self.doc.block_at(r.end);
                self.doc.block_at(r.start)..=last
            }),
        };
        let at = blocks.as_ref().map_or(key.block, |b| *b.start());
        let start = self.doc.blocks.get(at).map_or(0, |b| b.range.start);
        let info = code::new_info(&cx.settings.code_blocks, &self.doc.src, start);
        match blocks.and_then(|b| rich::wrap_code(&self.doc, b, &info)) {
            Some((text, n)) => self.apply_sel(cx, text, Sel::field(FieldKey::body(at), 0..n), EditKind::Other),
            None => {
                let (block, _) = code::block("", &info, self.doc.newline);
                self.insert_block(cx, key, &block);
            }
        }
    }

    /// Insert a table, code block or divider after the caret's block (in
    /// place of an empty line), ready to type in.
    fn insert_block(&mut self, cx: &mut Cx, key: FieldKey, block: &str) {
        let Some(b) = self.doc.blocks.get(key.block) else { return };
        let empty_line = self.doc.line(key.block).is_some_and(|p| p.style == LineStyle::default() && p.content.is_empty());
        let at = if empty_line { b.range.start } else { b.range.end };
        let mut text = cx.note.text.clone();
        let chars = text.get(..at).map_or(0, |s| s.chars().count());
        let inserted = commands::insert_block(&mut text, chars..chars, block);
        let start = commands::byte_at(&text, inserted.start);
        let end = commands::byte_at(&text, inserted.end);
        if block == "---" && end >= text.len() {
            text.push_str(self.doc.newline);
        }
        self.apply_with(
            cx,
            text,
            self.sel.clone(),
            |s| {
                let b = s.doc.block_at(start);
                match s.doc.blocks.get(b).map(|blk| &blk.kind) {
                    Some(Kind::Table(_)) => {
                        let first = FieldKey { block: b, row: 0, col: 0 };
                        Sel::field(first, 0..s.field_len(first))
                    }
                    Some(Kind::Code(_)) => {
                        let body = FieldKey::body(b);
                        Sel::field(body, 0..s.field_len(body))
                    }
                    Some(Kind::Rule) if b + 1 < s.doc.blocks.len() => s.enter_block(b + 1, false, None),
                    _ => s.resolve(Caret::Source(end)),
                }
            },
            EditKind::Other,
        );
    }

    fn open_link_editor(&mut self) {
        let Some((key, range)) = self.linkable() else { return };
        if self.sel.focus != Focus::Field(key) {
            self.set_sel(Sel::field(key, range));
        }
        let at = self.sel.range.start;
        let existing = if self.sel.range.is_empty() {
            rich::link_extent(&self.content, at)
        } else {
            rich::link_extent(&self.content, at).filter(|r| r.start <= self.sel.range.start && self.sel.range.end <= r.end)
        };
        let range = existing.clone().unwrap_or_else(|| self.sel.range.clone());
        let text = self.content.slice(range.clone()).text;
        let link = existing.as_ref().and_then(|r| self.content.attr.get(r.start)).and_then(|a| a.link.as_deref());
        let target = link.map(|l| l.target(&text).to_owned()).unwrap_or_default();
        let image = match link {
            Some(Link::Image(dest)) => Some(dest.clone()),
            _ => None,
        };
        let anchor = self
            .field_geo(key)
            .map(|f| {
                let g = self.focused_galley(key).unwrap_or_else(|| Arc::clone(&f.galley));
                let caret = g.pos_from_cursor(CCursor::new(range.end));
                let top = self.geo.get(key.block).map_or(0.0, |g| g.top);
                vec2(f.text.x + caret.min.x, top + f.text.y + caret.max.y + 4.0)
            })
            .unwrap_or_default();
        self.link = Some(LinkEdit { key, range, text, target, existing: existing.is_some(), image, refused: false, focus: true, anchor });
    }

    fn finish_link(&mut self, cx: &mut Cx, edit: LinkEdit, remove: bool) {
        let key = edit.key;
        if self.sel.focus != Focus::Field(key) || self.doc.field_kind(key).is_none_or(|k| k == FieldKind::Literal) {
            return;
        }
        let range = edit.range.start.min(self.content.len())..edit.range.end.min(self.content.len());
        let target = edit.target.trim();
        if remove || target.is_empty() {
            if edit.existing {
                let c = rich::set_link(&self.doc, key, range.clone(), None, "");
                self.apply_sel(cx, c.text, Sel::field(key, range), EditKind::Other);
            }
            return;
        }
        let label = if edit.text.trim().is_empty() { target.to_owned() } else { edit.text.clone() };
        let link = match &edit.image {
            Some(dest) if dest.trim() == target => Link::Image(dest.clone()),
            Some(_) => Link::Image(image_dest(target)),
            None => link_for(target, &label),
        };
        let current = self.content.slice(range.clone()).text;
        let n = label.chars().count();
        let text = if range.is_empty() {
            rich::set_link(&self.doc, key, range.clone(), Some(link.clone()), &label).text
        } else if label == current {
            rich::set_link(&self.doc, key, range.clone(), Some(link.clone()), "").text
        } else {
            let mut attr = typing_attr(&self.content, &range);
            attr.link = None;
            let first = rich::edit(&self.doc, key, range.clone(), &label, &attr);
            let doc = Doc::parse(&first.text);
            rich::set_link(&doc, key, range.start..range.start + n, Some(link.clone()), "").text
        };
        // What can't be written as asked leaves the note as it was and the
        // form open, to change what was typed: the text must be one link,
        // the one asked for, and a picture's address must read back (unless
        // it is the address the picture already had).
        let readable = match &link {
            Link::Image(want) => edit.image.as_ref() == Some(want) || links::parse_destination(want).is_some(),
            _ => true,
        };
        let applied = || {
            let attrs = Doc::parse(&text).rich(key).content.attr;
            attrs.get(range.start..range.start + n).is_some_and(|a| {
                a.first().is_some_and(|f| f.link.as_deref() == Some(&link)) && a.iter().all(|x| x.same_link(&a[0]))
            })
        };
        if !(readable && applied()) {
            self.want_focus = false;
            self.link = Some(LinkEdit { refused: true, focus: true, ..edit });
            return;
        }
        self.apply_kept(cx, rich::Change { text, caret: Caret::Field(key, range.start + n) });
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// What a click or menu asked for while blocks were drawn.
enum Do {
    Select(Sel),
    ToggleTask(usize),
    Open(String),
    /// Open the file of the image with this index in `Formatted::embeds`.
    OpenImage(usize),
    Table(usize, TableOp),
    EndOfNote,
    /// A picture's menu changes the note (a new size, taken out).
    Change(view::Change),
    /// The image with this index is dragged above the line that starts at
    /// this byte, to this side.
    Move(usize, usize, Option<Side>),
    /// A picture was clicked: the caret goes after it (source characters).
    Caret(usize),
    /// Put a suggestion in place of a misspelled word.
    Spell(FieldKey, spell::Hit, String),
    /// Something done to the code block with this index.
    Code(usize, CodeOp),
    /// Edit an equation: a block, or the character here of a field.
    Equation(FieldKey, Option<usize>),
}

enum CodeOp {
    /// Its code was copied: the caret stays where it was.
    Copied,
    /// Show the list of languages under a button there on screen.
    Languages(Rect),
    ToText,
    Delete,
}

/// The character under point `p` (relative to the galley), if any.
fn char_at(galley: &Galley, p: Vec2) -> Option<usize> {
    let c = galley.cursor_from_pos(p).index.0;
    [c.checked_sub(1), Some(c)].into_iter().flatten().find(|&i| {
        let a = galley.pos_from_cursor(CCursor::new(i));
        let b = galley.pos_from_cursor(CCursor::new(i + 1));
        (a.min.y - b.min.y).abs() < 0.5 && a.y_range().contains(p.y) && (a.min.x..b.min.x).contains(&p.x)
    })
}

impl Formatted {
    /// Sizes of the pictures laid out this frame, in order.
    #[cfg(test)]
    pub(super) fn placed_picture_sizes(&self) -> Vec<Vec2> {
        self.geo.iter().flat_map(|g| g.tiles.iter()).filter(|t| t.label.is_none()).map(|t| t.rect.size()).collect()
    }

    /// What following the link over character `at` of field `key` does.
    fn follow(&self, content: &Content, key: FieldKey, at: usize) -> Option<Do> {
        if let Some(Link::Image(_)) = content.attr.get(at)?.link.as_deref() {
            return self.image_at(key, at).map(Do::OpenImage);
        }
        link_target(content, at).map(Do::Open)
    }

    /// The image (index in `embeds`) whose text holds visible character
    /// `at` of field `key`.
    fn image_at(&self, key: FieldKey, at: usize) -> Option<usize> {
        let byte = self.doc.offset(key, at);
        let i = self.embeds.partition_point(|e| e.markup.end <= byte);
        self.embeds.get(i).filter(|e| e.markup.contains(&byte)).map(|_| i)
    }
}

/// Where the link over character `at` goes.
fn link_target(content: &Content, at: usize) -> Option<String> {
    content.attr.get(at)?.link.as_ref()?;
    let ext = rich::link_extent(content, at)?;
    let link = content.attr.get(ext.start)?.link.clone()?;
    Some(link.target(&content.slice(ext).text).to_owned())
}

fn paint_check(painter: &egui::Painter, center: Pos2, side: f32, checked: bool, hovered: bool, style: &Style) {
    let rect = Rect::from_center_size(center, vec2(side, side));
    if checked {
        painter.rect_filled(rect, 3.0, style.accent);
        let s = side;
        let points = vec![
            center + vec2(-0.28 * s, 0.0),
            center + vec2(-0.08 * s, 0.22 * s),
            center + vec2(0.3 * s, -0.22 * s),
        ];
        painter.add(egui::Shape::line(points, Stroke::new(1.8, Color32::WHITE)));
    } else {
        let color = if hovered { style.accent } else { style.weak };
        painter.rect_stroke(rect, 3.0, Stroke::new(1.4, color), StrokeKind::Inside);
    }
}

impl Formatted {
    #[allow(clippy::too_many_lines)]
    // The page's place and look, the frame's edits and how pictures are drawn.
    #[allow(clippy::too_many_arguments)]
    fn paint(&mut self, ui: &mut egui::Ui, origin: Pos2, width: f32, style: &Style, cx: &mut Cx, area: Rect, pics: &mut Pictures) {
        self.galley = None;
        let mut actions: Vec<Do> = Vec::new();
        let (pressed, shift, touch) = ui.input(|i| (i.pointer.primary_pressed(), i.modifiers.shift, i.any_touches()));
        // Under everything else: the margins beside the text and between
        // blocks take the caret to the nearest line. (Touching them scrolls.)
        let page = ui.interact(area, cx.base.with("page"), Sense::click());
        if let Some(p) = page.interact_pointer_pos().filter(|_| pressed && !touch && page.is_pointer_button_down_on()) {
            let spot = self.spot_at(p - origin);
            actions.push(Do::Select(self.press(spot, shift)));
        }
        // The click that brought the caret there ends outside its text.
        let hold = !self.deferred.is_empty() || page.clicked();
        let head = match self.sel.focus {
            Focus::Span(s) => self.spot_rect(s.head, width).map(|r| r.translate(origin.to_vec2())),
            _ => None,
        };
        let geo = std::mem::take(&mut self.geo);
        let focus = self.sel.focus;
        let editing = self.active || self.want_focus;
        let clip = ui.clip_rect();
        let painter = ui.painter().clone();
        let visuals = ui.visuals().clone();
        let grid = visuals.widgets.noninteractive.bg_stroke.color;
        let selection_fill = visuals.selection.bg_fill.gamma_multiply(0.45);
        // What is selected stays marked, fainter, while the focus is
        // elsewhere (a menu, the sidebar).
        let mut selected = visuals.clone();
        if !editing {
            selected.selection.bg_fill = visuals.selection.bg_fill.gamma_multiply(0.6);
        }
        let mut before = None;
        let mut beside: Vec<(usize, &Tile)> = Vec::new();
        let spelling = spell::active();
        let spell_color = spell::color(ui);

        let span = match focus {
            Focus::Span(s) => {
                self.hold_focus(ui, cx.base, area, head);
                Some(s)
            }
            _ => None,
        };

        for (i, g) in geo.iter().enumerate() {
            let rect = g.whole(width).translate(origin.to_vec2());
            let holds = match focus {
                Focus::Field(k) => k.block == i,
                Focus::Block(b) => b == i,
                Focus::Span(_) => false,
            };
            let carried = |t: &Tile| self.embeds.get(t.embed).is_some_and(|e| pics.cache.held.is_some_and(|h| h.at == e.markup.start));
            if !clip.intersects(g.drawn(width).translate(origin.to_vec2())) && !holds && !g.tiles.iter().any(carried) {
                continue;
            }
            let span = span.filter(|s| s.blocks().contains(&i));
            let at = |v: Vec2| origin + vec2(v.x, g.top + v.y);
            // A checkbox goes on top of its line's click area, after the fields.
            let mut check = None;

            // Decorations under the text.
            match &g.deco {
                Deco::Line { marker, indent, marker_w, quote } => {
                    let row = g.fields.first().map_or(style.size * 0.6, |f| {
                        f.text.y + f.galley.rows.first().map_or(f.galley.size().y / 2.0, |r| r.rect().center().y)
                    });
                    let mid = at(vec2(indent + marker_w * 0.45, row));
                    if *quote {
                        let bar = Rect::from_min_size(at(vec2(indent + 1.0, 0.0)), vec2(3.0, g.height));
                        painter.rect_filled(bar, 1.5, style.accent.gamma_multiply(0.7));
                    }
                    match marker {
                        Marker::None => {}
                        Marker::Bullet(bullet) => bullet.paint(&painter, mid, style.size, style.accent),
                        Marker::Number(n) => {
                            let top = g.fields.first().map_or(0.0, |f| f.text.y);
                            let pos = at(vec2(indent + marker_w - style.size * 0.35 - n.size().x, top));
                            painter.galley(pos, Arc::clone(n), style.accent);
                        }
                        Marker::Check(checked) => check = Some((mid, *checked)),
                    }
                }
                Deco::Table { cols, rows, .. } => {
                    let (Some(&right), Some(&first), Some(&last)) = (cols.last(), rows.first(), rows.last()) else { continue };
                    let table = Rect::from_min_max(at(vec2(0.0, first)), at(vec2(right, last)));
                    if let Some(&header) = rows.get(1) {
                        let head = Rect::from_min_max(table.min, at(vec2(right, header)));
                        painter.rect_filled(head, 0.0, visuals.faint_bg_color);
                    }
                    if let Some(s) = span {
                        let edge = |edges: &[f32], i: usize| edges.get(i).copied().unwrap_or(0.0);
                        let cells = s.cells().map(|(r, c)| {
                            Rect::from_min_max(at(vec2(edge(cols, c.start), edge(rows, r.start))), at(vec2(edge(cols, c.end), edge(rows, r.end))))
                        });
                        selection::paint_whole(&painter, cells.unwrap_or(table), &selected);
                    }
                    let stroke = Stroke::new(1.0, grid);
                    for &x in cols {
                        painter.vline(origin.x + x, table.y_range(), stroke);
                    }
                    for &y in rows {
                        painter.hline(table.x_range(), origin.y + g.top + y, stroke);
                    }
                    // Add a row or column: shown while the table is in use.
                    let strip = Rect::from_min_size(egui::pos2(table.left(), table.bottom()), vec2(width, TABLE_STRIP));
                    let in_use = matches!(focus, Focus::Field(k) if k.block == i) || ui.rect_contains_pointer(table.union(strip));
                    if in_use {
                        let t = self.doc.table(i);
                        let (n_rows, n_cols) = t.map_or((0, 0), |t| (t.rows.len(), t.cols));
                        let mut child = ui.new_child(UiBuilder::new().max_rect(strip.shrink2(vec2(0.0, 1.0))).layout(Layout::left_to_right(Align::Center)));
                        let small = |s: &str| egui::Button::new(egui::RichText::new(s).small().color(style.weak)).frame(false);
                        if child.add(small("+ Row")).on_hover_text("Add a row at the end").clicked() {
                            actions.push(Do::Table(i, TableOp::InsertRow(n_rows)));
                        }
                        if child.add(small("+ Column")).on_hover_text("Add a column at the right").clicked() {
                            actions.push(Do::Table(i, TableOp::InsertCol(n_cols)));
                        }
                        child.label(egui::RichText::new("Right-click a cell for more").small().color(style.weak.gamma_multiply(0.7)));
                    }
                }
                Deco::Code(c) => {
                    style.code.paint_frame(&painter, c.frame.all.translate(at(Vec2::ZERO).to_vec2()));
                    // Code shown as its source has no room for them.
                    if let Some(f) = g.fields.first().filter(|_| style.code.numbers && c.info.is_some()) {
                        let left = at(c.frame.view.min.to_vec2()).x;
                        style.code.paint_numbers(&painter, &f.galley, at(vec2(0.0, f.text.y)), left);
                    }
                }
                Deco::Rule => {
                    let id = cx.base.with(("block", i));
                    let r = super::keep_focus(ui.ctx(), hold, || ui.interact(rect, id, Sense::click()));
                    if focus == Focus::Block(i) {
                        painter.rect_filled(rect.shrink2(vec2(0.0, 2.0)), 4.0, selection_fill);
                        self.keep_focus(ui, id);
                    } else if span.is_some() {
                        selection::paint_whole(&painter, rect, &selected);
                    }
                    painter.hline(rect.x_range(), rect.center().y, Stroke::new(1.0, grid));
                    if pressed && r.is_pointer_button_down_on() {
                        actions.push(Do::Select(self.press(Spot::new(FieldKey::body(i), 0), shift)));
                    }
                }
                Deco::Equation(galley, place) => {
                    let id = cx.base.with(("block", i));
                    let r = super::keep_focus(ui.ctx(), hold, || ui.interact(rect, id, Sense::click()));
                    if focus == Focus::Block(i) {
                        painter.rect_filled(rect.shrink2(vec2(0.0, 2.0)), 4.0, selection_fill);
                        self.keep_focus(ui, id);
                    } else if span.is_some() {
                        selection::paint_whole(&painter, rect, &selected);
                    }
                    painter.galley(at(*place), Arc::clone(galley), style.text);
                    if pressed && r.is_pointer_button_down_on() {
                        actions.push(Do::Select(self.press(Spot::new(FieldKey::body(i), 0), shift)));
                    }
                    if r.clicked() && !shift {
                        actions.push(Do::Equation(FieldKey::body(i), None));
                    }
                    let r = r.on_hover_cursor(CursorIcon::PointingHand);
                    if let Some(problem) = r.hovered().then(|| rich::equation_of(&self.doc, i)).flatten().and_then(math::problem) {
                        r.on_hover_text(problem.message);
                    }
                }
                Deco::Pictures => {
                    // Under the pictures, which keep their own clicks and menus.
                    let id = cx.base.with(("block", i));
                    let r = super::keep_focus(ui.ctx(), hold, || ui.interact(rect, id, Sense::click()));
                    if focus == Focus::Block(i) {
                        self.keep_focus(ui, id);
                    } else if span.is_some() {
                        selection::paint_whole(&painter, rect, &selected);
                    }
                    if pressed && r.is_pointer_button_down_on() {
                        actions.push(Do::Select(self.press(Spot::new(FieldKey::body(i), 0), shift)));
                    }
                }
            }

            // The fields: painted, or the live TextEdit for the caret's.
            let line_block = matches!(g.deco, Deco::Line { .. });
            if let Some(lines) = self.rules.as_mut() {
                match &g.deco {
                    // On paper the rules mark the rows of a table.
                    Deco::Table { rows, .. } => rows.iter().skip(1).for_each(|y| lines.add(origin.y + g.top + y)),
                    Deco::Pictures if g.height == 0.0 => {}
                    Deco::Rule | Deco::Pictures | Deco::Equation(..) => lines.add(rect.bottom()),
                    // A code block covers the rules behind it.
                    Deco::Line { .. } | Deco::Code(_) => {}
                }
            }
            let view = clip.translate(-(origin.to_vec2() + vec2(0.0, g.top)));
            let caret = match focus {
                Focus::Field(k) => Some(k),
                _ => None,
            };
            for f in &g.fields_in(i, view, caret) {
                let pos = at(f.text);
                let on_screen = |r: Rect| r.translate(origin.to_vec2() + vec2(0.0, g.top));
                let hit = on_screen(f.hit);
                let id = cx.base.with(f.key);
                let is_cell = self.doc.field_kind(f.key) == Some(FieldKind::Cell);
                // The field's layout, where it is drawn and its misspelled words.
                let mut spelled: Option<(Arc<Galley>, Pos2, Misspelled)> = None;
                let live = focus == Focus::Field(f.key) && editing;
                let response = if live {
                    // Clicks in the field's padding place the caret too.
                    let pad = ui.interact(hit, id.with("pad"), Sense::click_and_drag());
                    if pressed && pad.is_pointer_button_down_on() {
                        if let Some(p) = pad.interact_pointer_pos() {
                            let at = f.galley.cursor_from_pos(p - pos).index.0;
                            self.sel = self.press(Spot::new(f.key, at), shift);
                            self.pending = None;
                            self.push_cursor = true;
                        }
                    }
                    if std::mem::take(&mut self.push_cursor) {
                        let (from, to) = (CCursor::new(self.sel.anchor().at), CCursor::new(self.sel.head().at));
                        put_cursors(ui.ctx(), id, CCursorRange::two(from, to));
                    }
                    let anchor = self.sel.anchor();
                    if std::mem::take(&mut self.want_focus) {
                        ui.memory_mut(|m| m.request_focus(id));
                    }
                    let look = f.look;
                    let content = &self.content;
                    let caret_at = self.sel.range.end;
                    // Room for the caret in the space beside a cell's text.
                    let hang = (f.text.x - f.hit.left() - 3.0).max(0.0);
                    let pending = self.style();
                    let broken = cx.marks.broken;
                    let field_hits = &f.hits;
                    let mut typed: Option<Arc<Galley>> = None;
                    let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
                        let text = buf.as_str();
                        // Find's matches stay marked until the text changes.
                        let same = text == content.text;
                        if look.mono {
                            // Long code isn't read and laid out again while
                            // nothing is typed.
                            if same {
                                return Arc::clone(&f.galley);
                            }
                            let galley = ui.fonts_mut(|fonts| fonts.layout_job(code_job(text, look, style, f.wrap, &[])));
                            typed = Some(Arc::clone(&galley));
                            return galley;
                        }
                        let attrs: Cow<'_, [Attr]> =
                            if same { Cow::Borrowed(&content.attr) } else { Cow::Owned(provisional(content, text, pending)) };
                        let hits = if same { field_hits.as_slice() } else { &[] };
                        if same && wrap == f.wrap && look.align == Align::Min && content.attr.iter().any(|a| a.math.is_some()) {
                            // Its equations aren't read again on every frame.
                            return Arc::clone(&f.galley);
                        }
                        let galley = field_text(ui, text, &attrs, look, style, wrap, hits, broken, &f.beside);
                        // The caret after what is being typed at it.
                        let caret = (caret_at + text.chars().count()).saturating_sub(content.attr.len());
                        aligned_at(galley, look.align, wrap, caret, hang)
                    };
                    let base_font = format_for(style, look, &Attr::default()).font_id;
                    // Code that scrolls sideways is as wide as it is, with
                    // room for what is typed this frame.
                    let wide = if f.view.is_some() { f.galley.size().x.max(f.wrap) + f.wrap } else { f.wrap };
                    let te_rect = Rect::from_min_size(pos, vec2(wide, f.galley.size().y.max(1.0)));
                    let mut child = ui.new_child(UiBuilder::new().max_rect(te_rect).layout(Layout::top_down(Align::Min)));
                    if is_cell {
                        // A letter wider than its column stays in its cell.
                        child.shrink_clip_rect(hit);
                    }
                    if let Some(view) = f.view {
                        child.shrink_clip_rect(on_screen(view));
                    }
                    // Code keeps its Windows line endings in the field.
                    super::cross_line_endings(ui, id, &self.buf, false);
                    let mut buf = line_endings::Paired::new(&mut self.buf, Some(self.doc.newline));
                    let mut edit = TextEdit::multiline(&mut buf)
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .margin(egui::Margin::ZERO)
                        .desired_width(wide)
                        .desired_rows(1)
                        .lock_focus(true)
                        .font(base_font.clone())
                        .layouter(&mut layouter);
                    if !look.mono {
                        edit = edit.return_key(None);
                    }
                    let ctx = child.ctx().clone();
                    let out = crate::caret::field(&mut child, cx.caret, &base_font, |ui| super::keep_focus(&ctx, hold, || edit.show(ui)));
                    let response = out.response.response.clone();
                    // The next frame draws this layout: long code is read and
                    // laid out once for each key, not again as the note's.
                    if let Some(galley) = typed.filter(|g| g.text() == self.buf) {
                        self.layouts.put(layout_id(&self.buf, f.look, f.wrap, &[], None), galley);
                    }
                    // Cmd+click (Ctrl+click) follows a link here too.
                    let command = ui.input(|i| i.modifiers.command);
                    let char_under = |p: Pos2| char_at(&out.galley, p - out.galley_pos);
                    if command && self.buf == self.content.text {
                        let link_at = |p: Pos2| char_under(p).and_then(|at| self.follow(&self.content, f.key, at));
                        if response.hovered() && response.hover_pos().and_then(link_at).is_some() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if response.clicked() {
                            if let Some(go) = response.interact_pointer_pos().and_then(link_at) {
                                actions.push(go);
                            }
                        }
                    }
                    if pics.look.display == ImageDisplay::OnHover && self.buf == self.content.text {
                        let image = response.hover_pos().and_then(char_under).and_then(|at| self.image_at(f.key, at));
                        if let Some(e) = image.and_then(|i| self.embeds.get(i)) {
                            response.clone().on_hover_ui_at_pointer(|ui| view::preview(ui, e, pics));
                        }
                    }
                    self.galley = Some((f.key, Arc::clone(&out.galley), out.galley_pos));
                    if pressed && response.is_pointer_button_down_on() {
                        // Dragged into another field, it selects from here.
                        self.drag = response.interact_pointer_pos().map(|p| {
                            if shift { anchor } else { Spot::new(f.key, out.galley.cursor_from_pos(p - out.galley_pos).index.0) }
                        });
                    }
                    if let Some(lines) = self.rules.as_mut().filter(|_| line_block) {
                        for row in &out.galley.rows {
                            lines.add(out.galley_pos.y + row.max_y());
                        }
                    }
                    if response.has_focus() {
                        super::leave_line_ending(ui.ctx(), id, &self.buf, &out.state);
                        if let Some(c) = out.cursor_range {
                            let c = line_endings::cursors_outside(&self.buf, c);
                            let range = super::char_range(&c);
                            if range != self.sel.range {
                                before.get_or_insert(self.sel.range.clone());
                                if self.buf == self.content.text {
                                    // The caret moved: a pending style no longer applies.
                                    self.pending = None;
                                    self.lead = None;
                                    if self.history.join == Join::Typing {
                                        self.history.join = Join::Auto;
                                    }
                                }
                                self.sel.range = range;
                            }
                            self.sel.back = c.primary.index < c.secondary.index;
                        }
                    }
                    if self.buf != self.content.text {
                        before.get_or_insert(self.sel.range.clone());
                    }
                    if let (Deco::Code(c), Some(view), Some(_)) = (&g.deco, f.view, &before) {
                        // The caret moved: long lines follow it.
                        self.follow_caret(ui.ctx(), &style.code, &out.galley, c.nth, view.width());
                    }
                    if spelling && !look.mono {
                        let attrs = if self.buf == self.content.text { Cow::Borrowed(&self.content.attr) } else { Cow::Owned(provisional(&self.content, &self.buf, self.style())) };
                        let caret = response.has_focus().then_some(self.sel.range.end);
                        // The words on screen: a long paragraph is checked as it scrolls.
                        let shown = spell::words_around(&self.buf, spell::visible_chars(&out.galley, out.galley_pos, child.clip_rect()));
                        let mut wrong = spell::misspelled(&self.buf, &spell::within(&prose_of(&self.buf, &attrs), &shown), caret);
                        if cx.composing {
                            // An input method's text isn't written yet: no
                            // marks in it (or touching it) until it is.
                            let (range, insert) = diff(&self.content.text, &self.buf, caret);
                            let typing = range.start..range.start + insert.chars().count();
                            wrong.retain(|w| w.end < typing.start || w.start > typing.end);
                        }
                        spell::underline(child.painter(), &out.galley, out.galley_pos, &wrong, spell_color);
                        spelled = Some((Arc::clone(&out.galley), out.galley_pos, wrong.into()));
                    }
                    // Its padding is part of the code for a right-click.
                    if look.mono { response | pad } else { response }
                } else {
                    let painter = match f.view {
                        Some(view) => painter.with_clip_rect(on_screen(view).expand(1.0).intersect(clip)),
                        None if is_cell => painter.with_clip_rect(hit),
                        None => painter.clone(),
                    };
                    let marked = match (focus, span) {
                        // Its table is marked instead.
                        (_, Some(_)) if is_cell => None,
                        (_, Some(s)) => s.in_field(f.key, false).map(|r| {
                            let blocks = s.blocks();
                            // In a code block it stays inside the frame.
                            let around = f.view.map_or(rect, on_screen);
                            (r, (*blocks.start() < i).then_some(around.top()), (*blocks.end() > i).then_some(around.bottom()))
                        }),
                        // Find marks its own matches.
                        (Focus::Field(k), _) if k == f.key && f.hits.is_empty() && !self.sel.range.is_empty() => Some((self.sel.range.clone(), None, None)),
                        _ => None,
                    };
                    let galley = match marked {
                        Some((range, above, below)) => selection::paint_selected(&painter, &f.galley, pos, range, (above, below), &selected),
                        None => Arc::clone(&f.galley),
                    };
                    painter.galley(pos, galley, style.text);
                    if spelling && !f.look.mono {
                        let wrong = self.field_spelling(f.key);
                        spell::underline(&painter, &f.galley, pos, &wrong, spell_color);
                        spelled = Some((Arc::clone(&f.galley), pos, wrong));
                    }
                    if let Some(lines) = self.rules.as_mut().filter(|_| line_block) {
                        for row in &f.galley.rows {
                            lines.add(pos.y + row.max_y());
                        }
                    }
                    let r = ui.interact(hit, id, Sense::click_and_drag());
                    let command = ui.input(|i| i.modifiers.command);
                    let link_at = |p: Pos2| -> Option<Do> {
                        let at = char_at(&f.galley, p - pos)?;
                        self.follow(&self.doc.rich(f.key).content, f.key, at)
                    };
                    if pics.look.display == ImageDisplay::OnHover {
                        let image = r.hover_pos().and_then(|p| char_at(&f.galley, p - pos)).and_then(|at| self.image_at(f.key, at));
                        if let Some(e) = image.and_then(|i| self.embeds.get(i)) {
                            r.clone().on_hover_ui_at_pointer(|ui| view::preview(ui, e, pics));
                        }
                    }
                    if command && r.hovered() {
                        if r.hover_pos().and_then(link_at).is_some() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                    } else if r.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::Text);
                    }
                    if pressed && r.is_pointer_button_down_on() {
                        if let Some(p) = r.interact_pointer_pos() {
                            match link_at(p).filter(|_| command) {
                                Some(go) => actions.push(go),
                                None => {
                                    let at = f.galley.cursor_from_pos(p - pos).index.0;
                                    actions.push(Do::Select(self.press(Spot::new(f.key, at), shift)));
                                }
                            }
                        }
                    }
                    r
                };
                if response.hovered() || response.clicked() {
                    if let Some(go) = self.point_at_equation(ui, &response, f, pos, live) {
                        actions.push(go);
                    }
                }
                if let Some((galley, at, wrong)) = spelled {
                    let text = || if live { self.buf.clone() } else { self.doc.rich(f.key).content.text };
                    if is_cell {
                        if response.secondary_clicked() {
                            let hit = response.interact_pointer_pos().and_then(|p| spell::hit_at(&galley, at, p, &text(), &wrong));
                            self.cell_spell = hit.map(|h| (f.key, h));
                        }
                    } else if let Some((hit, word)) = spell::popup(&response, |p| spell::hit_at(&galley, at, p, &text(), &wrong)) {
                        actions.push(Do::Spell(f.key, hit, word));
                    }
                }
                if is_cell {
                    let key = f.key;
                    // Not once Check spelling is off, even for a word found before.
                    let spell_hit = self.cell_spell.as_ref().filter(|(k, _)| spelling && *k == key).map(|(_, h)| h.clone());
                    response.context_menu(|ui| {
                        if let Some(hit) = &spell_hit {
                            if let Some(word) = spell::menu(ui, hit) {
                                actions.push(Do::Spell(key, hit.clone(), word));
                            }
                            ui.separator();
                        }
                        let mut op = None;
                        if ui.button("Insert row above").clicked() {
                            op = Some(TableOp::InsertRow(key.row.max(1)));
                        }
                        if ui.button("Insert row below").clicked() {
                            op = Some(TableOp::InsertRow(key.row + 1));
                        }
                        if ui.button("Insert column left").clicked() {
                            op = Some(TableOp::InsertCol(key.col));
                        }
                        if ui.button("Insert column right").clicked() {
                            op = Some(TableOp::InsertCol(key.col + 1));
                        }
                        if let Deco::Table { aligns, .. } = &g.deco {
                            if style.columns {
                                ui.separator();
                                // With cells selected, the columns of all of them.
                                let cols = match span {
                                    Some(s) if s.in_field(key, true).is_some() => s.cells().map(|(_, cols)| cols),
                                    _ => None,
                                };
                                let cols = cols.unwrap_or(key.col..key.col + 1);
                                let now = |align| cols.clone().all(|c| aligns.get(c) == Some(&align));
                                for (align, label) in [(Align::Min, "Align left"), (Align::Center, "Align centre"), (Align::Max, "Align right")] {
                                    if ui.add(egui::Button::new(label).selected(now(align))).clicked() {
                                        op = Some(TableOp::Align(cols.clone(), align));
                                    }
                                }
                            }
                        }
                        ui.separator();
                        if ui.add_enabled(key.row > 0, egui::Button::new("Delete row")).clicked() {
                            op = Some(TableOp::DeleteRow(key.row));
                        }
                        if ui.button("Delete column").clicked() {
                            op = Some(TableOp::DeleteCol(key.col));
                        }
                        if ui.button("Delete table").clicked() {
                            op = Some(TableOp::Delete);
                        }
                        if let Some(op) = op {
                            actions.push(Do::Table(key.block, op));
                            ui.close();
                        }
                    });
                }
                if matches!(&g.deco, Deco::Code(c) if c.info.is_some()) {
                    response.context_menu(|ui| {
                        let mut op = None;
                        if ui.button("Copy code").clicked() {
                            let code = if live { self.buf.as_str().into() } else { self.doc.field_source(f.key) };
                            code::copy(ui.ctx(), &self.code_alone(i, &code));
                            op = Some(CodeOp::Copied);
                        }
                        let language = ui.button("Change language\u{2026}");
                        if language.clicked() {
                            op = Some(CodeOp::Languages(Rect::from_min_size(language.rect.left_top(), Vec2::ZERO)));
                        }
                        ui.separator();
                        if ui.button("Turn into text").clicked() {
                            op = Some(CodeOp::ToText);
                        }
                        if ui.button("Delete code block").clicked() {
                            op = Some(CodeOp::Delete);
                        }
                        if let Some(op) = op {
                            actions.push(Do::Code(i, op));
                            ui.close();
                        }
                    });
                }
            }
            if let Deco::Code(c) = &g.deco {
                let frame = c.frame.translate(at(Vec2::ZERO).to_vec2());
                let id = cx.base.with(("code", i));
                let offset = self.code_x.get(c.nth).copied().unwrap_or(0.0).min(c.room);
                let to = code::scroll_bar(ui, &style.code, frame.view, id.with("scroll"), c.room, offset);
                if let Some(x) = self.code_x.get_mut(c.nth).filter(|_| to != offset) {
                    *x = to;
                    ui.ctx().request_repaint();
                }
                if let Some(info) = &c.info {
                    let key = FieldKey::body(i);
                    let live = focus == Focus::Field(key) && editing;
                    let source = || if live { Cow::Borrowed(self.buf.as_str()) } else { self.doc.field_source(key) };
                    if source().is_empty() {
                        let font = FontId::monospace(style.code.size);
                        painter.text(frame.view.min, egui::Align2::LEFT_TOP, code::hint(info), font, style.weak.gamma_multiply(0.8));
                    }
                    let open = self.languages.as_ref().is_some_and(|(p, _)| p.block == i);
                    match style.code.paint_bar(ui, frame.all, id, info, Some(open), || self.code_alone(i, &source())) {
                        code::Clicked::Nothing => {}
                        code::Clicked::Copy => actions.push(Do::Code(i, CodeOp::Copied)),
                        code::Clicked::Language(button) => actions.push(Do::Code(i, CodeOp::Languages(button))),
                    }
                }
            }
            if let Some((mid, checked)) = check {
                let side = style.size * 0.82;
                let hit = Rect::from_center_size(mid, vec2(side + 6.0, side + 6.0));
                // Not a focus stop: ticking a box leaves the caret where it was.
                let r = ui.interact(hit, cx.base.with(("check", i)), Sense::CLICK);
                let r = r.on_hover_cursor(CursorIcon::PointingHand);
                paint_check(&painter, mid, side, checked, r.hovered(), style);
                if r.clicked() {
                    actions.push(Do::ToggleTask(i));
                }
            }
            for t in &g.tiles {
                if t.side.is_some() {
                    beside.push((i, t));
                    continue;
                }
                let Some(e) = self.embeds.get(t.embed) else { continue };
                let tile = t.rect.translate(origin.to_vec2() + vec2(0.0, g.top));
                match &t.label {
                    None => {
                        // The caret's line has its pictures outlined.
                        pics.caret_line = (holds && editing).then_some(e.line);
                        view::draw(ui, tile, e, &cx.note.text, pics);
                    }
                    Some(label) => {
                        if focus == Focus::Block(i) {
                            painter.rect_filled(tile.expand(2.0), 4.0, selection_fill);
                        }
                        let icon = tile.left_center() + vec2(style.size * 0.55, 0.0);
                        icons::paint_sized(&painter, icon, Icon::Image, style.accent, style.size * 0.9);
                        let text = egui::pos2(tile.left() + style.size * 1.4, tile.center().y - label.size().y / 2.0);
                        painter.galley(text, Arc::clone(label), style.accent);
                        let r = ui.interact(tile, cx.base.with(("picture", t.embed)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                        if r.double_clicked() {
                            actions.push(Do::OpenImage(t.embed));
                        } else if r.clicked() {
                            actions.push(Do::Select(Sel::block(i)));
                        }
                        if pics.look.display == ImageDisplay::OnHover && e.file.is_some() {
                            r.on_hover_ui_at_pointer(|ui| view::preview(ui, e, pics));
                        } else {
                            r.on_hover_text("Double-click to open");
                        }
                    }
                }
            }
        }
        // Pictures at the sides go over the lines beside them, whose place
        // on the page is as wide as the page.
        for (i, t) in beside {
            let Some(e) = self.embeds.get(t.embed) else { continue };
            let holds = matches!(focus, Focus::Field(k) if k.block == i) || focus == Focus::Block(i);
            pics.caret_line = (holds && editing).then_some(e.line);
            let tile = t.rect.translate(origin.to_vec2() + vec2(0.0, geo[i].top));
            view::draw(ui, tile, e, &cx.note.text, pics);
            if span.is_some_and(|s| s.blocks().contains(&i)) && geo[i].height == 0.0 {
                selection::paint_whole(&painter, tile, &selected);
            }
        }
        if let Focus::Block(i) = focus {
            // Its bar, for a line of one picture.
            if let Some([t]) = geo.get(i).map(|g| g.tiles.as_slice()).filter(|_| editing) {
                if let (Some(e), None) = (self.embeds.get(t.embed), &t.label) {
                    let tile = t.rect.translate(origin.to_vec2() + vec2(0.0, geo[i].top));
                    view::bar(ui, cx.base.with("picture_bar"), tile, e, &cx.note.text, pics);
                }
            }
        }
        if let Some(InHand { at, by: Grip::Whole { grab, dropped } }) = pics.cache.held {
            actions.extend(self.drag_picture(ui, &geo, origin, width, (at, grab), dropped, pics));
        }
        // What the pictures' clicks and menus asked for.
        for request in pics.out.drain(..) {
            match request {
                Request::Change(change) => actions.push(Do::Change(change)),
                Request::Caret(at) => actions.push(Do::Caret(at)),
                other => self.requests.push(other),
            }
        }

        // An empty note shows what it's for.
        if cx.note.text.is_empty() {
            if let Some(f) = geo.first().and_then(|g| g.fields.first()) {
                let font = crate::theme::note(style.size);
                painter.text(origin + f.text, egui::Align2::LEFT_TOP, "Write a note…", font, style.weak);
            }
        }
        // Clicking below the last block continues the note.
        let below = Rect::from_min_max(egui::pos2(area.left(), origin.y + self.total), area.right_bottom());
        if below.height() > 1.0 {
            let r = ui.interact(below, cx.base.with("below"), Sense::click());
            if r.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::Text);
            }
            if pressed && !touch && r.is_pointer_button_down_on() {
                let end = Span::whole(&self.doc).head;
                if shift {
                    actions.push(Do::Select(self.press(end, true)));
                } else {
                    self.drag = Some(end);
                }
            }
            if r.clicked() && !shift {
                actions.push(Do::EndOfNote);
            }
        }
        self.geo = geo;

        // The TextEdit's typing, then what the clicks asked for. Typing that
        // followed a command this frame is written too: the command's edit
        // already reset the buffer to the new text, and the next command,
        // waiting for the next frame, must see this typing in the note.
        if let Some(before) = before {
            if self.buf != self.content.text && !cx.composing {
                let was = self.focus_id(cx.base);
                self.commit(cx, before);
                let now = self.focus_id(cx.base);
                if now != was && ui.memory(|m| m.has_focus(was)) {
                    // On another line now, which the next keys go to.
                    ui.memory_mut(|m| m.request_focus(now));
                }
            }
        }
        for action in actions {
            self.run(cx, action);
        }
    }

    /// Show where the picture held with the mouse (by where its markup
    /// starts) goes if it is let go, and move it there once it is. The page
    /// scrolls when it is held at its edge.
    #[allow(clippy::too_many_arguments)]
    fn drag_picture(&self, ui: &egui::Ui, geo: &[Geo], origin: Pos2, width: f32, (at, grab): (usize, Vec2), dropped: bool, pics: &mut Pictures) -> Option<Do> {
        let i = self.embeds.iter().position(|e| e.markup.start == at)?;
        let e = &self.embeds[i];
        let p = ui.input(|i| i.pointer.interact_pos())?;
        let view = ui.clip_rect();
        if dropped {
            pics.cache.hold(None);
            ui.ctx().request_repaint();
        }
        if !view.expand(selection::EDGE).contains(p) {
            return None;
        }
        // The gap between two blocks nearest to the pointer. One at a side
        // stands beside other lines, so until the pointer is below it, it is
        // its own top that counts: it can go straight across the page.
        let mut y = p.y.clamp(view.top(), view.bottom()) - origin.y;
        let own = geo.iter().find_map(|g| g.tiles.iter().find(|t| t.embed == i && t.side.is_some()).map(|t| t.rect.translate(vec2(0.0, g.top))));
        if let Some(own) = own.filter(|own| y < own.bottom()) {
            y = (y - grab.y).max(0.0);
            // A hand is never quite still.
            if (y - own.top()).abs() < STILL {
                y = own.top();
            }
        }
        let b = geo.partition_point(|g| g.top + g.height <= y).min(geo.len().checked_sub(1)?);
        let below = y > geo[b].top + geo[b].height / 2.0;
        let next = b + usize::from(below);
        let to = self.doc.blocks.get(next).map_or(self.doc.src.len(), |b| b.range.start);
        // One at a side goes to the side it is held at.
        let middle = p.x - grab.x + own.map_or(0.0, |r| r.width() / 2.0);
        let side = pics.look.side(e).map(|_| if middle < origin.x + width / 2.0 { Side::Left } else { Side::Right });
        if dropped {
            // One that text can't go beside now keeps its side.
            return Some(Do::Move(i, to, side.or(e.shown.side)));
        }
        let line = match geo.get(next) {
            Some(g) if next > 0 => (geo[next - 1].top + geo[next - 1].height + g.top) / 2.0,
            Some(g) => g.top,
            None => geo[b].top + geo[b].height,
        };
        let x = match side {
            None => Rangef::new(0.0, width),
            Some(Side::Left) => Rangef::new(0.0, width * 0.4),
            Some(Side::Right) => Rangef::new(width * 0.6, width),
        };
        let line = Rect::from_x_y_ranges(x, line - 1.5..=line + 1.5).translate(origin.to_vec2());
        ui.painter().rect_filled(line, 1.5, pics.accent);
        self.scroll_at_edge(ui, p);
        None
    }

    fn keep_focus(&mut self, ui: &egui::Ui, id: Id) {
        if std::mem::take(&mut self.want_focus) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let filter = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false };
        ui.memory_mut(|m| m.set_focus_lock_filter(id, filter));
    }

    fn run(&mut self, cx: &mut Cx, action: Do) {
        match action {
            Do::Select(sel) => {
                self.link = None;
                self.set_sel(sel);
                self.scroll = Scroll::None;
                self.want_focus = true;
            }
            Do::ToggleTask(block) => {
                let at = self.doc.blocks.get(block).map_or(0, |b| b.range.start);
                let line = self.doc.line_index(at);
                let mut text = cx.note.text.clone();
                if commands::toggle_task(&mut text, line) {
                    let sel = self.sel.clone();
                    self.apply_sel(cx, text, sel, EditKind::Other);
                }
                self.want_focus = true;
            }
            Do::Open(target) => cx.output.open_link = Some(target),
            Do::OpenImage(i) => {
                if let Some(e) = self.embeds.get(i) {
                    match &e.file {
                        Some(file) => self.requests.push(Request::Open(file.clone())),
                        // A web address opens in the browser.
                        None => cx.output.open_link = view::link_text(e, &cx.note.text),
                    }
                }
            }
            Do::Change(change) => {
                if !cx.composing && change.applies_to(&cx.note.text) {
                    let mut text = cx.note.text.clone();
                    text.replace_range(change.range.clone(), &change.text);
                    self.want_focus = true;
                    self.apply(cx, text, Caret::Source(change.range.start), EditKind::Other);
                }
            }
            Do::Move(i, to, side) => {
                let moved = self.embeds.get(i).filter(|_| !cx.composing).and_then(|e| view::moved(e, &cx.note.text, to, side));
                if let Some((edits, at)) = moved {
                    self.want_focus = true;
                    let old = cx.note.text.clone();
                    let text = links::apply(&old, &edits);
                    // What waits at a place in the note follows the lines
                    // between, which only changed places with the picture.
                    let follows = std::mem::take(&mut self.follows);
                    self.apply(cx, text.clone(), Caret::Source(at), EditKind::Other);
                    self.follows = follows;
                    if follows {
                        self.changes.push((old, edits));
                        // An address it stood behind may be a link now.
                        self.note_changes(text, &cx.note.text);
                    }
                }
            }
            Do::Caret(at) => {
                self.link = None;
                self.select_chars(&cx.note.text, at..at);
                self.scroll = Scroll::None;
                self.want_focus = true;
            }
            // Not while an input method is composing: its text isn't in
            // the note yet, so the word's place may be off.
            Do::Spell(..) if cx.composing => {}
            Do::Spell(key, hit, word) => {
                self.link = None;
                self.set_sel(Sel::field(key, hit.chars.clone()));
                self.scroll = Scroll::None;
                self.want_focus = true;
                // Only if the field still reads as it did when the menu opened.
                if self.sel == Sel::field(key, hit.chars.clone()) && spell::still_reads(&self.content.text, &hit.chars, &hit.word) {
                    // Only the letters that change, each keeping the styles
                    // at its place (re**ci**eve), with the caret after the
                    // word in the same undo step.
                    let c = rich::respell(&self.doc, key, hit.chars.clone(), &word);
                    self.apply(cx, c.text, c.caret, EditKind::Other);
                }
            }
            // The caret or selected cells, and the view, stay as they are.
            Do::Table(block, op @ TableOp::Align(..)) => {
                if let Some(c) = rich::table_op(&self.doc, block, op).filter(|c| c.text != cx.note.text) {
                    let sel = self.sel.clone();
                    self.want_focus = true;
                    self.apply_sel(cx, c.text, sel, EditKind::Other);
                    // The caret may be far from this table.
                    self.scroll = Scroll::None;
                }
            }
            Do::Table(block, op) => {
                if let Some(c) = rich::table_op(&self.doc, block, op) {
                    self.want_focus = true;
                    self.apply(cx, c.text, c.caret, EditKind::Other);
                }
            }
            Do::Code(_, CodeOp::Copied) => self.want_focus |= self.active,
            Do::Code(block, CodeOp::Languages(button)) => {
                self.link = None;
                // Clicked again, the button closes the list.
                self.languages = match self.languages.take() {
                    Some((open, _)) if open.block == block => None,
                    _ => Some((Picker::new(block, button), self.version)),
                };
                self.want_focus = self.languages.is_none();
            }
            Do::Code(block, op) => {
                let change = match op {
                    CodeOp::ToText => rich::code_to_text(&self.doc, block),
                    _ => self.doc.blocks.get(block).map(|_| rich::remove_block(&self.doc, block)),
                };
                if let Some(c) = change.filter(|_| !cx.composing) {
                    self.want_focus = true;
                    self.apply(cx, c.text, c.caret, EditKind::Other);
                }
            }
            Do::Equation(key, at) => self.edit_equation(cx, key, at),
            Do::EndOfNote => {
                let last = self.doc.blocks.len().saturating_sub(1);
                if self.doc.line(last).is_some() {
                    let sel = self.enter_block(last, true, None);
                    self.set_sel(sel);
                    self.want_focus = true;
                } else {
                    self.want_focus = true;
                    self.leave_below(cx, last);
                }
            }
        }
    }

    /// Scroll code sideways so that a caret put in it shows.
    fn reveal_in_code(&mut self, ctx: &egui::Context, look: &code::Look) {
        let code = self.geo.get(self.sel.head().key.block).and_then(|g| match &g.deco {
            Deco::Code(c) => g.fields.first().map(|f| (Arc::clone(&f.galley), c.nth, c.frame.view.width())),
            _ => None,
        });
        if let Some((galley, nth, view)) = code {
            self.follow_caret(ctx, look, &galley, nth, view);
        }
    }

    /// Scroll code laid out as `galley` so that the caret in it shows.
    /// `view`: how much of it shows at once.
    fn follow_caret(&mut self, ctx: &egui::Context, look: &code::Look, galley: &Galley, nth: usize, view: f32) {
        let caret = galley.pos_from_cursor(CCursor::new(self.sel.head().at)).left();
        let Some(x) = self.code_x.get_mut(nth) else { return };
        let to = code::reveal(look, *x, caret, view).clamp(0.0, code::overflow(look, galley.size().x, view));
        if to != *x {
            *x = to;
            ctx.request_repaint();
        }
    }

    /// The list of languages, under the button that opened it.
    fn language_list(&mut self, ui: &egui::Ui, cx: &mut Cx) {
        let Some((picker, version)) = self.languages.as_mut() else { return };
        let block = picker.block;
        // Not once the note has changed: the block may be another one.
        let Some(Kind::Code(code)) = self.doc.blocks.get(block).map(|b| &b.kind).filter(|_| *version == self.version) else {
            self.languages = None;
            return;
        };
        let mut used: Vec<&'static Language> = Vec::new();
        for b in &self.doc.blocks {
            if let Some(l) = matches!(&b.kind, Kind::Code(_)).then(|| self.doc.src.get(b.range.clone())).flatten().and_then(|s| syntax::of_block(markdown::fence_info(s.lines().next()?))) {
                if !used.contains(&l) {
                    used.push(l);
                }
            }
        }
        match picker.show(ui, cx.base.with("languages"), cx.settings, &code.lang, &used) {
            Picked::Nothing => return,
            Picked::Closed => {}
            Picked::Language(name) => {
                let text = rich::set_code_info(&self.doc, block, &syntax::renamed(&code.lang, &name));
                let sel = if matches!(self.sel.focus, Focus::Field(k) if k.block == block) { self.sel.clone() } else { Sel::caret(FieldKey::body(block), 0) };
                if let Some(text) = text {
                    self.apply_sel(cx, text, sel, EditKind::Other);
                }
            }
        }
        self.languages = None;
        self.want_focus = true;
    }

    /// The link editor, under the link it edits.
    fn link_editor(&mut self, ui: &egui::Ui, origin: Pos2, cx: &mut Cx) {
        let Some(edit) = self.link.as_mut() else { return };
        let mut done = None;
        let id = cx.base.with("link_editor");
        let area = egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(origin + edit.anchor).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(290.0);
                egui::Grid::new(id.with("grid")).num_columns(2).spacing(vec2(8.0, 6.0)).show(ui, |ui| {
                    ui.label("Text");
                    let text = ui.add(TextBox::new(TextEdit::singleline(&mut edit.text).hint_text("Shown in the note").desired_width(240.0)));
                    ui.end_row();
                    ui.label("Link");
                    let hint = if edit.image.is_some() { "Picture file or web address" } else { "Web address or note name" };
                    let target = ui.add(TextBox::new(TextEdit::singleline(&mut edit.target).hint_text(hint).desired_width(240.0)));
                    ui.end_row();
                    if std::mem::take(&mut edit.focus) {
                        if edit.text.is_empty() { &text } else { &target }.request_focus();
                    }
                    if (text.lost_focus() || target.lost_focus()) && ui.input(|i| i.key_pressed(Key::Enter)) {
                        done = Some(false);
                    }
                });
                if edit.refused {
                    let what = if edit.image.is_some() { "a picture link" } else { "a link here" };
                    ui.colored_label(ui.visuals().warn_fg_color, format!("This can't be written as {what}."));
                }
                ui.horizontal(|ui| {
                    if ui.button("Apply").clicked() {
                        done = Some(false);
                    }
                    if edit.existing && ui.button("Remove link").clicked() {
                        done = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        self.want_focus = true;
                        done = None;
                        edit.key.block = usize::MAX;
                    }
                });
            });
        });
        let cancelled = edit.key.block == usize::MAX
            || ui.input(|i| i.key_pressed(Key::Escape))
            || ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p)));
        if let Some(remove) = done {
            if let Some(edit) = self.link.take() {
                self.want_focus = true;
                self.finish_link(cx, edit, remove);
            }
        } else if cancelled {
            self.link = None;
            self.want_focus = true;
        }
    }

    /// A small bar under a link the caret is in: open, edit or remove it.
    fn link_bubble(&mut self, ui: &egui::Ui, cx: &mut Cx) {
        if !self.active || self.link.is_some() {
            return;
        }
        let Focus::Field(key) = self.sel.focus else { return };
        let Some((gk, galley, pos)) = self.galley.clone() else { return };
        if gk != key || self.doc.field_kind(key) == Some(FieldKind::Literal) {
            return;
        }
        let at = self.sel.range.end;
        let Some(ext) = rich::link_extent(&self.content, at) else { return };
        if at <= ext.start || self.buf != self.content.text {
            return;
        }
        let text = self.content.slice(ext.clone()).text;
        let Some(link) = self.content.attr.get(ext.start).and_then(|a| a.link.clone()) else { return };
        let target = link.target(&text).to_owned();
        let row = galley.pos_from_cursor(CCursor::new(ext.start));
        let anchor = pos + vec2(row.min.x, row.max.y + 4.0);
        let mut open = false;
        let mut edit = false;
        let mut remove = false;
        egui::Area::new(cx.base.with("link_bubble")).order(egui::Order::Foreground).fixed_pos(anchor).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let shown: String = if target.chars().count() > 48 {
                        format!("{}…", target.chars().take(47).collect::<String>())
                    } else {
                        target.clone()
                    };
                    open = ui.link(shown).on_hover_text("Open").clicked();
                    ui.separator();
                    edit = ui.small_button("Edit").clicked();
                    remove = ui.small_button("Remove").clicked();
                });
            });
        });
        if open {
            cx.output.open_link = Some(target);
        } else if edit {
            self.open_link_editor();
        } else if remove {
            let c = rich::set_link(&self.doc, key, ext.clone(), None, "");
            let sel = self.sel.clone();
            self.apply_sel(cx, c.text, sel, EditKind::Other);
            self.want_focus = true;
        }
        if edit || remove || open {
            self.want_focus = true;
        }
    }
}

// ---------------------------------------------------------------------------
// The frame
// ---------------------------------------------------------------------------

/// Draw and edit the note in formatted mode. `scroll_to` is a source
/// character to jump to; `hold` the place that stays where it is (see
/// [`super::Zoomed`]).
#[allow(clippy::too_many_arguments)]
/// Returns where the caret is on screen, for showing where dropped pictures
/// will go.
pub(super) fn show(
    ui: &mut egui::Ui,
    note: &mut OpenNote,
    ed: &mut EditorState,
    root: &Path,
    settings: &Settings,
    look: NoteLook,
    keymap: &Keymap,
    active: Active,
    palette_open: bool,
    links: Option<Links>,
    scroll_to: Option<usize>,
    hold: Option<Option<f32>>,
    output: &mut EditorOutput,
) -> Option<Rect> {
    let base = ui.make_persistent_id("formatted_body");
    let f = &mut ed.rich;
    if *f.rel != *note.rel {
        f.rel = note.rel.as_str().into();
    }
    f.sync(&note.text);
    let style = Style::from_ui(ui, look.font_size, settings).zoomed(look.zoom).with_lists(look.lists);
    let rel = Rc::clone(&f.rel);
    let broken = move |link: &Link, label: &str| links.is_some_and(|l| l.index.broken(link.target(label), &rel));
    let mut pastes = std::mem::take(&mut ed.pastes);
    let mut painter = ed.painter;
    let mut cx = Cx {
        ctx: ui.ctx().clone(),
        note,
        settings,
        output,
        base,
        now: ui.input(|i| i.time),
        composing: ed.composing,
        caret: None,
        pastes: &mut pastes,
        painter: &mut painter,
        marks: LinkMarks { gen: links.map(|l| l.index.generation()), broken: &broken },
    };
    if std::mem::take(&mut ed.reselect) {
        // The text was rewritten from outside (a renamed note's links): the
        // caret keeps its place without scrolling.
        f.select_chars(&cx.note.text, ed.selection.clone());
        f.scroll = Scroll::None;
    }
    // A suggestion clicked last frame (the click took focus from the text).
    if let Some(pick) = ed.links.take_click() {
        if let Some(vim) = &mut ed.vim {
            vim.picked(&pick.markup(false));
        }
        f.insert_pick(&mut cx, pick);
        f.want_focus = true;
    }

    if let Some(ch) = scroll_to {
        let at = commands::byte_at(&cx.note.text, ch);
        f.select_at(at);
        f.scroll = Scroll::Center;
    }
    if std::mem::take(&mut ed.focus_body) {
        f.want_focus = true;
    }
    let focus_id = f.focus_id(base);
    if ed.vim.is_some() && ed.focused && ui.input(|i| i.key_pressed(Key::Escape)) && ui.memory(|m| m.focused().is_none()) {
        // A field the caret only just went to can't have asked for Escape yet.
        ui.memory_mut(|m| m.request_focus(focus_id));
    }
    let has_focus = ui.memory(|m| m.has_focus(focus_id));
    f.active = has_focus;
    let vims = has_focus && super::vim::has_ctrl(ed);
    let f = &mut ed.rich;
    let mut active = Active { editor: active.note && has_focus, typing: active.typing || has_focus, vim: vims, ..active };
    if has_focus {
        // Tab and the arrow keys are the note's, also in the first frame of a
        // line just moved to, before its focus lock holds.
        ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }
    if !palette_open && ui.input_mut(|i| keymap.take(i, active, |a| a == Shortcut::FindInNote)).is_some() {
        ed.find.start();
    }

    // An input method's provisional text is left to the TextEdit entirely,
    // which takes over from a selection of several fields.
    let ime_event = ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Ime(_))));
    let composed = ed.composing;
    if has_focus {
        ui.input(|i| {
            for event in &i.events {
                if let Event::Ime(ime) = event {
                    ed.composing = matches!(ime, egui::ImeEvent::Preedit { text, .. } if !text.is_empty());
                }
            }
        });
    } else {
        f.deferred.clear();
        ed.composing = false;
    }
    cx.composing = ed.composing;
    let composes = |e: &Event| {
        matches!(e, Event::Ime(egui::ImeEvent::Preedit { text, .. } | egui::ImeEvent::Commit(text)) if !text.is_empty())
    };
    if has_focus && ime_event && matches!(f.sel.focus, Focus::Span(_)) && ui.input(|i| i.events.iter().any(composes)) {
        let before = f.version;
        f.type_over(&mut cx);
        // Empty table cells had nothing to take out.
        f.replacing = Some(f.version).filter(|&now| ed.composing && now != before);
    }
    f.follows = !ed.marks.is_empty();
    cx.caret = (!ed.composing).then(|| crate::caret::Look::of(&settings.caret, ed.caret_mode));
    // Text typed into a field that has since lost focus is written now.
    if !has_focus && !ed.composing && f.buf != f.content.text {
        let before = f.sel.range.clone();
        f.commit(&mut cx, before);
    }

    let mut action = ed.pending.take().filter(|_| !ed.composing);
    if has_focus && !ime_event && !ed.composing && f.buf != f.content.text {
        // A command acts on the note with everything typed before it.
        let before = f.sel.range.clone();
        f.commit(&mut cx, before);
    }
    let mut rest = Vec::new();
    if let Some(vim) = ed.vim.as_mut().filter(|_| has_focus) {
        let popup = ed.links.choosing();
        if vim.keys.inserting() && (ime_event || ed.composing) {
            rest = vim.note_composed(ui, popup, cx.now, composed);
        } else if !ed.composing {
            let handled;
            (handled, rest) = vim::keys(ui, f, vim, &mut cx, popup);
            active.vim &= !vim.keys.inserting();
            if handled {
                ed.links.close();
            }
        }
    }
    if has_focus && !ime_event && !ed.composing {
        if let Some((at, event, shortcut)) = f.pick(ui, keymap, active, &ed.links) {
            if ed.links.takes(&event) {
                // The open suggestions take Up, Down, Enter, Tab and Escape,
                // once what was typed before the key is in the query.
                ui.input_mut(|i| i.events.insert(at.min(i.events.len()), event));
                if let Some(pick) = ed.links.keys(ui) {
                    if let Some(vim) = &mut ed.vim {
                        vim.picked(&pick.markup(false));
                    }
                    f.insert_pick(&mut cx, pick);
                }
            } else {
                match shortcut.and_then(toolbar::for_shortcut) {
                    Some(a) => action = action.or(Some(a)),
                    None => {
                        if f.handle(&event, &mut cx) {
                            f.wait_for_field(ui, at);
                        } else {
                            // The TextEdit's own key: back where it was.
                            ui.input_mut(|i| i.events.insert(at.min(i.events.len()), event));
                        }
                    }
                }
            }
        }
    }
    f.deferred.append(&mut rest);
    if let Some(step) = ed.history_action.take().filter(|_| !ed.composing && !ime_event) {
        if ed.vim.is_some() && step == toolbar::HistoryAction::Redo && f.history.can_redo() {
            let at = f.step_vim(&mut cx, true);
            f.set_sel(f.spanned(at, at));
        } else {
            f.undo(&mut cx, step == toolbar::HistoryAction::Redo);
        }
        f.want_focus = true;
    } else if let Some(action) = action {
        f.format(&mut cx, action);
    }

    if ed.find.open {
        ed.find.visible_only = true;
        let mut original = None;
        f.lead(&mut ed.marks);
        ed.marks.follow(&cx.note.text);
        let result = ed.find.show(ui, &mut cx.note.text, |o| original = Some(o.to_owned()));
        // Replacements apart from each other leave the pictures between
        // them where they were.
        ed.marks.follow_edits(&result.edits, &cx.note.text);
        if let (true, Some(original)) = (result.changed, original) {
            f.replaced(&mut cx, &original);
        }
        if let Some(sel) = result.select {
            let text = cx.note.text.clone();
            f.select_chars(&text, sel);
            f.scroll = Scroll::Center;
        }
        if !ed.find.open {
            f.want_focus = true;
        }
    }

    let sig = (style, ui.ctx().pixels_per_point().to_bits(), crate::theme::font_generation());
    f.layouts.begin(sig);
    let mut scroll = egui::ScrollArea::vertical().id_salt("formatted").auto_shrink([false, false]).animated(hold.is_none());
    let opened = std::mem::take(&mut ed.reset_scroll[0]) || cx.note.text.is_empty();
    if opened {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    let still = ed.page.clicked && !opened && hold.is_none() && scroll_to.is_none();
    let mut marked = None;
    if let Some(vim) = &mut ed.vim {
        scroll = scroll.animated(false);
        marked = vim.hits(&cx.note.text).filter(|_| !ed.find.open);
        let own = vim.at.filter(|at| vim.spots == Some((f.sel.anchor(), f.sel.head())) && matches!(f.sel.focus, Focus::Field(key) if key == at.key));
        ed.caret_mode = vim.caret(own.map(|spot| spot.at));
    }
    cx.caret = (!ed.composing).then(|| crate::caret::Look::of(&settings.caret, ed.caret_mode));
    let hits = if ed.find.open { Some((ed.find.hits(), ed.find.active)) } else { marked.as_deref().map(|hits| (hits, usize::MAX)) };
    let asked_focus = f.want_focus;
    let note_rel = Rc::clone(&f.rel);
    let mut pics = Pictures {
        cache: &mut ed.images,
        root,
        note: &note_rel,
        look: view::Look::of(settings, look.zoom),
        accent: ui.visuals().hyperlink_color,
        warn: crate::theme::palette(ui, settings).warn,
        caret_line: None,
        draw: settings.drawing.on && links.is_some(),
        out: Vec::new(),
        hands: if settings.image_mouse { Hands::Move } else { Hands::None },
    };
    let mut caret = None;
    scroll.show(ui, |ui| {
        let avail = ui.available_width();
        let place = look.place(avail);
        let width = place.width.max(MIN_WRAP * 2.0);
        ui.add_space(place.top);
        let left = ui.max_rect().left() + place.left;
        let top = ui.cursor().top().round();
        let origin = egui::pos2(left.round(), ed.page.top(ui.ctx(), top, still));
        // How far from its place a click holds the page in this frame.
        let moved = vec2(0.0, origin.y - top);
        let held = hold.map(|at| at.unwrap_or(ui.clip_rect().top())).and_then(|y| Some((y, f.place_at(y)?)));
        f.origin = origin;
        f.view = Some(ui.clip_rect().translate(-origin.to_vec2()));
        f.find_images(&cx.note.text, root);
        f.layout(ui, &style, width, hits, &mut pics, cx.marks);
        if let Some((y, now)) = held.and_then(|(y, held)| Some((y, f.y_of(&held)?))) {
            super::keep_in_place(ui, origin.y + now, y);
        }
        // Room to scroll the last line up from the page's edge, and to click
        // under a short note: down to that edge.
        let room = (ui.clip_rect().height() * 0.4).max(48.0).max((ui.available_height() - f.total).floor() - 1.0);
        // Notebook paper is ruled across the whole page, margins included.
        let page: Rangef = ui.max_rect().x_range();
        let slot = look.paper.then(|| paper::reserve(ui));
        f.rules = slot.map(|_| paper::Lines::new(ui, page));
        let (area, _) = ui.allocate_exact_size(vec2(avail, f.total + room), Sense::hover());
        let area = area.translate(moved);
        f.drag_select(ui, base);
        f.paint(ui, origin, width, &style, &mut cx, area, &mut pics);
        if let (Some(slot), Some(lines)) = (slot, f.rules.take()) {
            lines.paint(ui, slot, origin.y + f.total, style.line_height(ui));
        }
        // Bring the caret into view after a jump or a move between blocks.
        let view = ui.clip_rect();
        let wanted = match std::mem::take(&mut f.scroll) {
            Scroll::Selection if f.selection_shows(view.translate(moved).y_range()) => Scroll::None,
            Scroll::Selection => Scroll::Reveal,
            other => other,
        };
        if let Some(vim) = &mut ed.vim {
            f.follow_vim(ui, vim, origin - moved, width, &style.code);
            vim.scrolls |= wanted != Scroll::None;
            if let (Focus::Span(_), Some(at), Some(look)) = (f.sel.focus, vim.at, cx.caret) {
                f.paint_cursor(ui, at, look, &style);
            }
        }
        if wanted != Scroll::None {
            f.reveal_in_code(ui.ctx(), &style.code);
            if let Some(rect) = f.spot_rect(f.sel.head(), width) {
                let rect = rect.translate(origin.to_vec2() - moved);
                ui.scroll_to_rect(rect, (wanted == Scroll::Center).then_some(Align::Center));
                // Asked for while the page is still moving, it stops as far
                // off as the page moved in this frame: ask until it's there.
                let seen = view.top() <= rect.top() && rect.bottom() <= view.bottom() || rect.height() >= view.height();
                if wanted == Scroll::Reveal && !seen && ui.input(|i| i.smooth_scroll_delta.y == 0.0) {
                    f.scroll = wanted;
                }
            }
        }
        // Link suggestions while typing after `[[`.
        let focused = ui.memory(|m| m.has_focus(f.focus_id(base)));
        match links.filter(|_| settings.link_suggestions && !cx.composing) {
            Some(l) if focused => {
                let rows = settings.link_suggestion_rows.clamp(3, 15) as usize;
                f.track_links(&mut ed.links, l, cx.note, rows);
            }
            // A click on the list takes focus before the list sees it.
            Some(_) if ed.links.awaiting_click(ui) => {}
            _ => ed.links.close(),
        }
        if let Some(start) = ed.links.start() {
            if let Some((_, galley, pos)) = &f.galley {
                let anchor = galley.pos_from_cursor(CCursor::new(start.saturating_sub(2))).translate(pos.to_vec2());
                if ui.clip_rect().intersects(anchor) {
                    ed.links.show(ui, anchor, settings);
                }
            }
            // Escape closes the list instead of leaving the text.
            let filter = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
            ui.memory_mut(|m| m.set_focus_lock_filter(f.focus_id(base), filter));
        } else {
            f.link_bubble(ui, &mut cx);
        }
        f.link_editor(ui, origin, &mut cx);
        f.equation_form(ui, origin, &mut cx);
        f.language_list(ui, &mut cx);
        caret = f.caret_rect(origin, width);
    });
    f.layouts.end();
    if !ed.composing && f.replacing.is_some() {
        // Where nothing was written, the lines taken out for it come back.
        let focus = f.want_focus || ui.memory(|m| m.has_focus(f.focus_id(base)));
        if f.buf == f.content.text && f.give_back(&mut cx.note.text) {
            cx.output.changed = true;
            f.want_focus = focus;
            ui.ctx().request_repaint();
        }
        f.replacing = None;
    }
    f.lead(&mut ed.marks);
    let released = std::mem::take(&mut f.released);
    f.report(&cx.note.text, &mut ed.selection);
    if f.update_styles_on(settings.editor_format_word) {
        ui.ctx().request_repaint();
    }
    ed.focused = ui.memory(|m| m.has_focus(f.focus_id(base)));
    if let Some(vim) = &mut ed.vim {
        f.leave_vim(ui, vim, base, ed.focused, ed.composing);
    }
    // As the frame leaves it: a change arriving before the next frame
    // (a dropped picture) knows focus went on to the caret's new field.
    ed.rich.active = ed.focused;
    // egui takes keyboard focus from every widget a click misses in the
    // frame it lands, so focus asked for while a click lands elsewhere (a
    // toolbar button) is asked for again in the next frame. Not when that
    // click opened an equation's form, which has it then.
    if asked_focus && !ed.focused && ed.rich.equation.is_none() && ui.input(|i| i.pointer.any_click()) {
        ed.rich.want_focus = true;
        ui.ctx().request_repaint();
    }
    // A found file goes to its image even if the text moves meanwhile.
    for request in std::mem::take(&mut ed.rich.requests) {
        cx.output.images.push(mark_image_request(ed, cx.note, request));
    }
    (ed.pastes, ed.painter) = (pastes, painter);
    if released && painter.on() {
        ed.pending = Some(Action::Paint);
        ui.ctx().request_repaint();
    }
    caret
}

#[cfg(test)]
mod tests {
    use super::super::{jump_to, show as editor_show};
    use super::*;
    use crate::notes::bullets::Bullets;
    use crate::notes::store::hash_str;
    use egui::{Context, PointerButton, RawInput};

    pub(super) struct H {
        ctx: Context,
        pub(super) note: OpenNote,
        pub(super) ed: EditorState,
        pub(super) settings: Settings,
        keymap: Keymap,
        opened: Vec<String>,
        links: Option<(crate::notes::links::LinkIndex, crate::notes::store::NoteStore)>,
        /// The last note the editor asked to create.
        created: Option<String>,
        /// What the last frame painted.
        shapes: Vec<egui::epaint::ClippedShape>,
        /// The notes folder picture links are relative to (none by default).
        root: PathBuf,
        /// Picture requests the editor passed on (open a file, find one).
        images: Vec<Request>,
        /// What was copied last.
        pub(super) copied: Option<String>,
    }

    pub(super) fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, modifiers, physical_key: None, pressed: true, repeat: false }
    }

    impl H {
        pub(super) fn new(text: &str) -> Self {
            let ctx = Context::default();
            ctx.set_fonts(crate::theme::builtin_fonts());
            let mut h = Self {
                ctx,
                note: OpenNote {
                    rel: "Biology/Week 3.md".into(),
                    title: None,
                    text: text.into(),
                    saved_hash: hash_str(text),
                    last_edit: None,
                    disk_mtime: None,
                    checkpoint: None,
                },
                ed: EditorState::default(),
                settings: Settings::default(),
                keymap: Keymap::default(),
                opened: Vec::new(),
                links: None,
                created: None,
                shapes: Vec::new(),
                root: std::env::temp_dir().join("magnetite-formatted-tests-no-notes"),
                images: Vec::new(),
                copied: None,
            };
            jump_to(&mut h.ed, text.chars().count());
            h.frame(Vec::new());
            h.frame(Vec::new());
            assert!(h.ed.focused, "a jump focuses the formatted editor");
            // A picture's file is looked at off the UI thread, and its card
            // or picture changes the layout when the answer comes: wait for
            // it, so that clicks land where the last frame put the text.
            h.until("pictures to be looked at", |h| h.ed.images.idle());
            h
        }

        pub(super) fn frame_with(&mut self, events: Vec<Event>, modifiers: Modifiers) {
            let input = RawInput {
                events,
                modifiers,
                focused: true,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 600.))),
                ..Default::default()
            };
            let mut opened = None;
            let mut created = None;
            let mut images = Vec::new();
            let output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let active = Active { window: true, note: true, ..Default::default() };
                    let links = self.links.as_ref().map(|(index, notes)| Links { index, notes });
                    let out = editor_show(ui, &mut self.note, &mut self.ed, &self.root, &self.settings, &self.keymap, active, false, links);
                    opened = out.open_link;
                    created = out.create_note;
                    images = out.images;
                });
            });
            self.opened.extend(opened);
            self.images.extend(images);
            if created.is_some() {
                self.created = created;
            }
            self.shapes = output.shapes;
            self.copied = output.platform_output.commands.into_iter().rev().find_map(|c| match c {
                egui::OutputCommand::CopyText(text) => Some(text),
                _ => None,
            }).or_else(|| self.copied.take());
        }

        pub(super) fn frame(&mut self, events: Vec<Event>) {
            self.frame_with(events, Modifiers::NONE);
        }

        pub(super) fn key(&mut self, modifiers: Modifiers, key: Key) {
            self.frame_with(vec![press(key, modifiers)], modifiers);
            self.frame_with(vec![Event::Key { key, modifiers, physical_key: None, pressed: false, repeat: false }], modifiers);
        }

        pub(super) fn typed(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.into())]);
            self.frame(Vec::new());
        }

        pub(super) fn ctx(&self) -> &Context {
            &self.ctx
        }

        pub(super) fn f(&self) -> &Formatted {
            &self.ed.rich
        }

        /// Screen position `offset` from the start of a field's text.
        pub(super) fn field_pos(&self, key: FieldKey, offset: Vec2) -> Pos2 {
            let f = self.f();
            let g = &f.geo[key.block];
            let fg = g.field(key).expect("field laid out");
            f.origin + vec2(0.0, g.top) + fg.text + offset
        }

        pub(super) fn click_at(&mut self, pos: Pos2) {
            self.frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            ]);
            self.frame(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
            self.frame(Vec::new());
        }

        /// Click just after the end of a field's text.
        pub(super) fn click_end(&mut self, key: FieldKey) {
            let f = self.f();
            let fg = f.geo[key.block].field(key).expect("field");
            let row = fg.galley.rows.last().map_or(5.0, |r| r.rect().center().y);
            let pos = self.field_pos(key, vec2(fg.galley.size().x + 1.0, row));
            self.click_at(pos);
        }

        pub(super) fn sel(&self) -> Sel {
            self.f().sel.clone()
        }

        /// A notes folder holding `files` (and this note), indexed for links.
        pub(super) fn with_notes(&mut self, name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
            let root = std::env::temp_dir().join(format!("magnetite-formatted-links-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let own = [(self.note.rel.as_str(), self.note.text.as_str())];
            for (rel, text) in files.iter().chain(&own) {
                let path = root.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            let mut notes = crate::notes::store::NoteStore::new(root.clone());
            notes.scan();
            let mut index = crate::notes::links::LinkIndex::default();
            index.refresh(&notes, &Default::default(), None);
            self.links = Some((index, notes));
            root
        }

        /// Colours of the painted text that starts with `start`.
        fn colors_of(&self, start: &str) -> Vec<Color32> {
            fn find(shape: &egui::Shape, start: &str) -> Option<Vec<Color32>> {
                match shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with(start) => {
                        Some(t.galley.job.sections.iter().map(|s| s.format.color).collect())
                    }
                    egui::Shape::Vec(v) => v.iter().find_map(|s| find(s, start)),
                    _ => None,
                }
            }
            self.shapes.iter().find_map(|c| find(&c.shape, start)).unwrap_or_else(|| panic!("{start:?} not painted"))
        }

        /// How many notebook paper rules the last frame drew.
        fn rules(&self) -> usize {
            fn count(shape: &egui::Shape) -> usize {
                match shape {
                    egui::Shape::Vec(v) => v.iter().map(count).sum(),
                    egui::Shape::LineSegment { stroke, .. } if stroke.color == paper::rule_color(&egui::Visuals::dark()) => 1,
                    _ => 0,
                }
            }
            self.shapes.iter().map(|c| count(&c.shape)).sum()
        }
    }

    pub(super) fn cell(block: usize, row: usize, col: usize) -> FieldKey {
        FieldKey { block, row, col }
    }

    const NOTE: &str = "# Cell biology\n\nSee [[Week 2|last week]] first.\n\n| Organelle | Job |\n| --- | --- |\n| Nucleus | DNA |\n| Ribosome |  |\n\n![A cell](cell.png)\n";

    #[test]
    fn a_click_beside_the_text_or_between_blocks_keeps_the_focus() {
        for (dx, dy) in [(200.0, -7.0), (200.0, 3.0), (-30.0, 5.0)] {
            let mut h = H::new("- a\n\n| h | i |\n| --- | --- |\n| z | x |\n");
            h.frame(Vec::new());
            let pos = h.field_pos(FieldKey { block: 2, row: 0, col: 0 }, vec2(dx, dy));
            let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            // Held for a few frames, as a real one is.
            for events in [vec![Event::PointerMoved(pos)], vec![button(true)], vec![], vec![], vec![button(false)], vec![], vec![]] {
                h.frame(events);
            }
            assert!(h.ed.focused, "{dx} {dy}");
            h.typed("b");
            assert!(h.note.text.contains("| bh |") || h.note.text.contains("| hb |"), "{dx} {dy} {}", h.note.text);
        }
    }

    #[test]
    fn a_click_that_ends_in_the_frame_it_started_places_the_caret() {
        let text = "one two\n---\n| h | i |\n| --- | --- |\n| z | x |\n```\ncode\n```\n$$x$$\nlast";
        let block = |h: &H, i: usize| h.f().origin + vec2(50.0, h.f().geo[i].top + h.f().geo[i].height / 2.0);
        let place = |h: &H, at: usize| match at {
            0 => h.field_pos(FieldKey::body(0), vec2(200.0, 5.0)),
            1 => h.field_pos(FieldKey::body(0), vec2(-30.0, 5.0)),
            2 => block(h, 1),
            3 => h.field_pos(cell(2, 1, 1), vec2(3.0, 5.0)),
            4 => h.field_pos(cell(2, 1, 1), vec2(-3.0, 5.0)),
            5 => h.field_pos(FieldKey::body(3), vec2(200.0, 5.0)),
            6 => block(h, 4),
            _ => h.f().origin + vec2(50.0, h.f().total + 30.0),
        };
        // As the window passes them on, in how many frames it takes.
        let send = |h: &mut H, events: Vec<Event>, modifiers: Modifiers| {
            let (mut clicks, mut input) = (crate::clicks::Clicks::default(), RawInput { events, ..Default::default() });
            loop {
                clicks.prepare(&h.ctx, &mut input, |_, _| None);
                h.frame_with(std::mem::take(&mut input.events), modifiers);
                if !clicks.waiting() {
                    break;
                }
            }
        };
        for (at, focused, shift) in (0..32).map(|i| (i / 4, i % 2 == 1, i / 2 % 2 == 1)) {
            // One event a frame, or all of them in one, also with the
            // pointer somewhere else by its end.
            let [slow, quick, moved] = [(false, false), (true, false), (true, true)].map(|(quick, moved)| {
                let mut h = H::new(text);
                h.frame(Vec::new());
                if focused {
                    h.click_end(FieldKey::body(5));
                }
                let (pos, away) = (place(&h, at), h.field_pos(cell(2, 0, 0), vec2(3.0, 5.0)));
                let modifiers = if shift { Modifiers::SHIFT } else { Modifiers::NONE };
                let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers };
                let mut events = vec![Event::PointerMoved(pos), button(true), button(false)];
                if moved {
                    events.push(Event::PointerMoved(away));
                }
                if quick {
                    send(&mut h, events, modifiers);
                } else {
                    events.into_iter().for_each(|e| h.frame_with(vec![e], modifiers));
                }
                h.frame(Vec::new());
                h.frame(Vec::new());
                h.frame(vec![Event::PointerMoved(pos + vec2(0.0, 60.0))]);
                let sel = h.sel();
                h.typed("Q");
                (h.ed.focused, sel, h.note.text)
            });
            // Typing goes into the note, or the form of an equation.
            let form = at == 6 && !shift;
            assert!(slow.0 != form && (at == 2 || slow.2.contains('Q') != form), "{at} {focused} {shift} {slow:?}");
            assert_eq!(quick, slow, "{at} {focused} {shift}");
            assert_eq!(moved, slow, "{at} {focused} {shift}");
        }
        // Tapping the margin of a touch screen only scrolls, however quickly.
        let mut h = H::new(text);
        h.frame(Vec::new());
        h.click_end(FieldKey::body(5));
        let (sel, pos) = (h.sel(), place(&h, 1));
        let touch = |phase| Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None };
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let tap = vec![touch(egui::TouchPhase::Start), Event::PointerMoved(pos), button(true), touch(egui::TouchPhase::End), button(false), Event::PointerGone];
        send(&mut h, tap, Modifiers::NONE);
        h.frame(Vec::new());
        assert_eq!(h.sel(), sel);
    }

    #[test]
    fn a_first_word_typed_again_keeps_the_space_after_it() {
        for before in ["# ", "- ", "| h |\n| --- |\n| "] {
            let mut h = H::new(&format!("{before}ab cd"));
            jump_to(&mut h.ed, before.chars().count() + 2);
            h.frame(Vec::new());
            for _ in 0..2 {
                h.key(Modifiers::NONE, Key::Backspace);
            }
            assert_eq!(h.note.text.trim_end_matches([' ', '|']), format!("{before}cd"));
            // A space typed there has nowhere to go either.
            h.typed(" ");
            assert_eq!(h.f().sel.range, 0..0, "{before}");
            h.typed("n");
            h.typed("o");
            assert_eq!(h.note.text.trim_end_matches([' ', '|']), format!("{before}no cd"));
            assert_eq!(h.f().sel.range, 2..2);
            // Not after the caret went somewhere else.
            let mut h = H::new(&format!("{before}a cd"));
            jump_to(&mut h.ed, before.chars().count() + 1);
            h.frame(Vec::new());
            h.key(Modifiers::NONE, Key::Backspace);
            h.key(Modifiers::NONE, Key::ArrowRight);
            h.key(Modifiers::NONE, Key::ArrowLeft);
            h.typed("n");
            assert_eq!(h.note.text.trim_end_matches([' ', '|']), format!("{before}ncd"));
        }
    }

    #[test]
    fn a_table_cell_is_clicked_typed_in_tabbed_through_and_undone() {
        let mut h = H::new(NOTE);
        let table = 4;
        assert!(matches!(h.f().doc.blocks[table].kind, Kind::Table(_)));
        // Click the empty "Job" cell of the Ribosome row and type.
        h.click_end(cell(table, 2, 1));
        assert_eq!(h.sel(), Sel::caret(cell(table, 2, 1), 0));
        h.typed("Makes proteins");
        assert!(h.note.text.contains("| Ribosome | Makes proteins |"), "{}", h.note.text);
        // Tab in the last cell adds a row.
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.sel(), Sel::caret(cell(table, 3, 0), 0));
        h.typed("Mitochondrion");
        h.key(Modifiers::NONE, Key::Tab);
        h.typed("Energy | ATP");
        assert!(h.note.text.contains("| Mitochondrion | Energy \\| ATP |"), "{}", h.note.text);
        // Shift+Tab selects the cell before; typing replaces it.
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.sel(), Sel::field(cell(table, 3, 0), 0..13));
        h.typed("Mitochondria");
        assert!(h.note.text.contains("| Mitochondria | Energy \\| ATP |"), "{}", h.note.text);
        // Undo walks back one edit at a time.
        h.key(Modifiers::COMMAND, Key::Z);
        assert!(h.note.text.contains("| Mitochondrion | Energy \\| ATP |"), "{}", h.note.text);
        h.key(Modifiers::COMMAND, Key::Z);
        assert!(h.note.text.contains("| Mitochondrion |  |"), "{}", h.note.text);
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        assert!(h.note.text.contains("| Mitochondrion | Energy \\| ATP |"), "{}", h.note.text);
        // The rest of the note is exactly as it was.
        assert!(h.note.text.starts_with("# Cell biology\n\nSee [[Week 2|last week]] first.\n\n| Organelle | Job |\n| --- | --- |\n| Nucleus | DNA |\n"));
        assert!(h.note.text.ends_with("\n\n![A cell](cell.png)\n"));
    }

    #[test]
    fn arrows_and_enter_move_between_cells_and_out_of_the_table() {
        let mut h = H::new("| a | b |\n| --- | --- |\n| c | d |\nafter");
        h.click_end(cell(0, 0, 0));
        h.key(Modifiers::NONE, Key::ArrowRight);
        assert_eq!(h.sel(), Sel::caret(cell(0, 0, 1), 0));
        h.key(Modifiers::NONE, Key::ArrowDown);
        assert_eq!(h.sel().focus, Focus::Field(cell(0, 1, 1)));
        h.key(Modifiers::NONE, Key::Enter);
        // After the last row, Enter adds a line between the table and "after".
        assert_eq!(h.note.text, "| a | b |\n| --- | --- |\n| c | d |\n\nafter");
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(1), 0));
        h.key(Modifiers::NONE, Key::ArrowUp);
        assert_eq!(h.sel().focus, Focus::Field(cell(0, 1, 0)));
    }

    /// Type one character a frame, as a person does.
    fn back(h: &mut H, steps: usize) {
        (0..steps).for_each(|_| h.key(Modifiers::NONE, Key::ArrowLeft));
    }

    fn typed_slowly(h: &mut H, text: &str) {
        text.chars().for_each(|c| h.typed(&c.to_string()));
    }

    #[test]
    fn a_style_turned_on_stays_on_over_spaces_until_turned_off() {
        for (key, a, z) in [(Key::B, "**", "**"), (Key::I, "*", "*"), (Key::E, "`", "`")] {
            let mut h = H::new("");
            typed_slowly(&mut h, "say ");
            h.key(Modifiers::COMMAND, key);
            typed_slowly(&mut h, "one two  three");
            assert_eq!(h.note.text, format!("say {a}one two  three{z}"));
            h.key(Modifiers::COMMAND, key);
            typed_slowly(&mut h, " and on");
            assert_eq!(h.note.text, format!("say {a}one two  three{z} and on"));
        }
        // Turned on before a space, taken back and typed again, with another.
        let mut h = H::new("so");
        h.key(Modifiers::COMMAND, Key::B);
        typed_slowly(&mut h, " it");
        for _ in 0..2 {
            h.key(Modifiers::NONE, Key::Backspace);
        }
        typed_slowly(&mut h, "x ");
        h.key(Modifiers::COMMAND, Key::I);
        typed_slowly(&mut h, "y z");
        assert_eq!(h.note.text, "so **x *y z***");
        // Off after a space: what comes next is plain, and so is the space.
        let mut h = H::new("");
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::H);
        typed_slowly(&mut h, "a ");
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::H);
        typed_slowly(&mut h, "b");
        assert_eq!(h.note.text, "==a== b");
        // The caret goes elsewhere: typing there is as the text there.
        let mut h = H::new("one two");
        h.key(Modifiers::COMMAND, Key::B);
        h.key(Modifiers::NONE, Key::ArrowLeft);
        h.key(Modifiers::NONE, Key::ArrowRight);
        typed_slowly(&mut h, " x");
        assert_eq!(h.note.text, "one two x");
        // Also with a key that stays in the line.
        let mut h = H::new("");
        typed_slowly(&mut h, "**abc**");
        h.key(Modifiers::NONE, Key::ArrowUp);
        assert_eq!(h.f().styles_on().marks, rich::BOLD);
        typed_slowly(&mut h, "x ");
        assert_eq!(h.note.text, "**x abc**");
        // But not with a marker or a link typed meanwhile.
        let mut h = H::new("");
        h.key(Modifiers::COMMAND, Key::B);
        typed_slowly(&mut h, "- a [[b]] c");
        assert_eq!(h.note.text, "- **a [[b]] c**");
    }

    #[test]
    fn a_click_anywhere_under_a_short_note_goes_to_its_end() {
        for text in ["one", "", "# One\n"] {
            for y in [200.0, 400.0, 590.0] {
                let mut h = H::new(text);
                h.ctx.memory_mut(|m| m.stop_text_input());
                h.frame(Vec::new());
                assert!(!h.ed.focused);
                h.click_at(egui::pos2(500.0, y));
                h.typed("x");
                assert_eq!(h.note.text, format!("{text}x"), "at {y}");
            }
        }
        // It doesn't make the page scroll.
        let mut h = H::new("one");
        h.frame(vec![Event::PointerMoved(egui::pos2(400.0, 300.0))]);
        let top = h.f().origin.y;
        h.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -50.0), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE }]);
        (0..30).for_each(|_| h.frame(Vec::new()));
        assert_eq!(h.f().origin.y, top);
    }

    #[test]
    fn a_word_or_the_next_text_is_formatted_as_the_setting_says() {
        for (word, want) in [(true, "a **word** b"), (false, "a wo**x**rd b")] {
            let mut h = H::new("a word b");
            h.settings.editor_format_word = word;
            h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 4));
            h.frame(Vec::new());
            h.key(Modifiers::COMMAND, Key::B);
            assert_eq!(h.f().styles_on().marks, rich::BOLD);
            if !word {
                h.typed("x");
            }
            assert_eq!(h.note.text, want);
        }
    }

    #[test]
    fn markdown_typed_around_text_formats_it() {
        let mut h = H::new("");
        typed_slowly(&mut h, "a **bold one** and `code` x");
        assert_eq!(h.note.text, "a **bold one** and `code` x");
        assert_eq!(h.f().content.text, "a bold one and code x");
        // Undo turns it back into what was typed.
        let mut h = H::new("- ");
        typed_slowly(&mut h, "*it*");
        assert_eq!(h.note.text, "- *it*");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.f().content.text, "*it*");
        typed_slowly(&mut h, " on");
        assert_eq!(h.f().content.text, "*it* on");
        // A letter taken back and typed again is in the word it was in.
        let mut h = H::new("");
        typed_slowly(&mut h, "**bolt**");
        h.key(Modifiers::NONE, Key::Backspace);
        typed_slowly(&mut h, "d on");
        assert_eq!(h.note.text, "**bold** on");
        // What comes after it stays plain when it is typed again.
        let mut h = H::new("");
        typed_slowly(&mut h, "**bold**,");
        h.key(Modifiers::NONE, Key::Backspace);
        typed_slowly(&mut h, ".");
        assert_eq!(h.note.text, "**bold**.");
        // Several characters in one frame.
        let mut h = H::new("");
        h.typed("- **a** and ~~b~~ [[c|d]] _e_ f_g_h, _i_");
        assert_eq!(h.f().content.text, "a and b d e f_g_h, i");
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "- **a** and ~~b~~ [[c|d]] *e* f\\_g\\_h, *i*\n- ");
        // An underscore that ends a cell, or the text before a click.
        let mut h = H::new("|  | b |\n| --- | --- |\n\nend");
        h.ed.rich.set_sel(Sel::caret(cell(0, 0, 0), 0));
        h.frame(Vec::new());
        typed_slowly(&mut h, "_all_");
        h.key(Modifiers::NONE, Key::Tab);
        typed_slowly(&mut h, "__c__");
        h.click_end(FieldKey::body(2));
        h.typed("!");
        assert_eq!(h.note.text, "| *all* | **c** |\n| --- | --- |\n\nend!");
        // In a name they are only underscores, wherever it is typed.
        for (text, typed, want) in [
            ("", "_foo_bar", "_foo_bar"),
            ("", "__init__x", "\\_\\_init\\_\\_x"),
            ("", "a _foo_bar_ _b_", "a *foo\\_bar* *b*"),
            ("", "_a_ _b_c", "*a* _b_c"),
            ("", "*it*s", "*it*s"),
            ("- [ ] ", "_foo_bar", "- [ ] _foo_bar"),
            ("word", "_it_ ", "*it* word"),
        ] {
            let at_once = |h: &mut H, t: &str| h.typed(t);
            for write in [typed_slowly, at_once] {
                let mut h = H::new(text);
                let start = if text == "word" { 0 } else { h.f().content.len() };
                h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), start));
                h.frame(Vec::new());
                write(&mut h, typed);
                let content = &h.f().content;
                assert!(content.same(&Doc::parse(want).rich(FieldKey::body(0)).content), "{typed}: {}", h.note.text);
                let len = content.len() - if text == "word" { 4 } else { 0 };
                assert_eq!(h.f().sel.range, len..len, "{typed}");
            }
        }
        let mut h = H::new("");
        typed_slowly(&mut h, "_foo_bar");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.f().content.text, "");
        // A letter typed after something else was done is new text.
        type Meanwhile<'a> = &'a dyn Fn(&mut H);
        let cases: [(Meanwhile, &str); 3] = [
            (&|h| (h.key(Modifiers::NONE, Key::Home), h.key(Modifiers::NONE, Key::End)).0, "*its*"),
            (&|h| h.key(Modifiers::COMMAND | Modifiers::ALT, Key::Num2), "## *it*s"),
            (&|h| (h.typed(" "), h.key(Modifiers::NONE, Key::Backspace)).0, "*it*s"),
        ];
        for (meanwhile, want) in cases {
            let mut h = H::new("");
            typed_slowly(&mut h, "_it_");
            meanwhile(&mut h);
            typed_slowly(&mut h, "s");
            assert_eq!(h.note.text, want);
        }
        // Kept as typed with undo, or like that before, it stays so.
        for text in ["*it*", "_it_"] {
            let mut h = H::new("");
            typed_slowly(&mut h, text);
            h.key(Modifiers::NONE, Key::Enter);
            h.key(Modifiers::COMMAND, Key::Z);
            h.key(Modifiers::COMMAND, Key::Z);
            assert_eq!(h.f().content.text, text);
            typed_slowly(&mut h, ", x");
            h.key(Modifiers::NONE, Key::Enter);
            assert_eq!(h.f().doc.rich(FieldKey::body(0)).content.text, format!("{text}, x"));
            for key in [Key::Enter, Key::Space] {
                let mut h = H::new(&text.replace('*', "\\*").replace('_', "\\_"));
                match key {
                    Key::Space => h.typed(" "),
                    _ => h.key(Modifiers::NONE, key),
                }
                assert!(h.f().doc.rich(FieldKey::body(0)).content.text.starts_with(text), "{}", h.note.text);
            }
        }
        // A style turned on stays on through a name, what is deleted from
        // text styled in it, a date and a paste. One only gone on in doesn't.
        type Typing<'a> = &'a dyn Fn(&mut H);
        let back = |h: &mut H, n: usize| (0..n).for_each(|_| h.key(Modifiers::NONE, Key::Backspace));
        let cases: [(bool, Typing, &str); 20] = [
            (true, &|h| typed_slowly(h, "_foo_bar baz"), "**_foo_bar baz**"),
            (true, &|h| (typed_slowly(h, "x *i*"), back(h, 1), typed_slowly(h, "more")).0, "**x more**"),
            (true, &|h| (typed_slowly(h, "x ==mart=="), back(h, 1), typed_slowly(h, "k on")).0, "**x ==mark== on**"),
            (true, &|h| (typed_slowly(h, "==art== *b*"), back(h, 3), typed_slowly(h, "t on")).0, "**==art== on**"),
            (true, &|h| (typed_slowly(h, "==mart=="), back(h, 1), typed_slowly(h, "k "), back(h, 2), typed_slowly(h, "k on")).0, "**==mark== on**"),
            (true, &|h| (typed_slowly(h, "==mart=="), back(h, 1), typed_slowly(h, "-*k* on")).0, "**==mar-*k*== on**"),
            (true, &|h| (typed_slowly(h, "==mart=="), back(h, 1), h.frame(vec![Event::Paste("k".into())]), typed_slowly(h, "et on")).0, "**==market== on**"),
            (true, &|h| (h.typed("x"), h.frame(vec![Event::Paste(" y".into())]), typed_slowly(h, " z")).0, "**x y z**"),
            (true, &|h| (h.frame(vec![Event::Paste("y ".into())]), typed_slowly(h, "z")).0, "y **z**"),
            (false, &|h| (typed_slowly(h, "hello"), h.key(Modifiers::COMMAND, Key::B), back(h, 1), typed_slowly(h, "o on")).0, "hello on"),
            (true, &|h| (typed_slowly(h, "Note"), h.key(Modifiers::COMMAND, Key::B), typed_slowly(h, ";"), back(h, 1), typed_slowly(h, ": x")).0, "**Note**: x"),
            (true, &|h| (typed_slowly(h, "Note"), h.key(Modifiers::COMMAND, Key::B), back(h, 1), typed_slowly(h, "ing"), back(h, 2), typed_slowly(h, "ce x")).0, "**Notice** x"),
            (false, &|h| (typed_slowly(h, "_foo "), h.key(Modifiers::COMMAND, Key::B), typed_slowly(h, "bar_x"), back(h, 6), typed_slowly(h, "l")).0, "\\_fool"),
            (false, &|h| (typed_slowly(h, "a b"), h.key(Modifiers::COMMAND, Key::B), back(h, 1), typed_slowly(h, "c d")).0, "a c d"),
            (true, &|h| (h.frame(vec![Event::Paste("on  ".into())]), back(h, 1), typed_slowly(h, "x")).0, "on **x**"),
            (false, &|h| (typed_slowly(h, "a b "), h.key(Modifiers::COMMAND, Key::B), typed_slowly(h, "x"), back(h, 1), typed_slowly(h, "c d")).0, "a b **c d**"),
            (false, &|h| (typed_slowly(h, "**bold** [[n]]"), back(h, 3), typed_slowly(h, "d")).0, "**bold**"),
            (false, &|h| (typed_slowly(h, "**bolt** x"), back(h, 3), typed_slowly(h, "d on")).0, "**bold** on"),
            (false, &|h| typed_slowly(h, "_Foo__bar"), "_Foo\\_\\_bar"),
            (false, &|h| typed_slowly(h, "__init__ and __x___"), "**init** and \\_\\_x\\_\\_\\_"),
        ];
        for (bold, write, want) in cases {
            let mut h = H::new("");
            if bold {
                h.key(Modifiers::COMMAND, Key::B);
            }
            write(&mut h);
            let content = &h.f().content;
            assert!(content.same(&Doc::parse(want).rich(FieldKey::body(0)).content), "{want}: {}", h.note.text);
        }
        let mut h = H::new("");
        h.key(Modifiers::COMMAND, Key::B);
        typed_slowly(&mut h, "x *two words*");
        back(&mut h, 5);
        typed_slowly(&mut h, "on");
        assert_eq!(h.f().content.text, "x two on");
        assert!([0, 2, 3, 4, 6, 7].iter().all(|&i| h.f().content.attr[i].has(rich::BOLD)), "{}", h.note.text);
        // It goes on after a link, and Copy formatting takes it along.
        let mut h = H::new("");
        h.key(Modifiers::COMMAND, Key::B);
        h.ed.rich.open_link_editor();
        h.ed.rich.link.as_mut().expect("open").target = "https://e.test/".into();
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Enter);
        typed_slowly(&mut h, " on ");
        assert_eq!(h.note.text, "[https://e.test/](https://e.test/) **on** ");
        h.ed.pending = Some(Action::CopyFormatting);
        h.frame(Vec::new());
        typed_slowly(&mut h, "x");
        h.key(Modifiers::COMMAND, Key::B);
        typed_slowly(&mut h, " it");
        h.ed.pending = Some(Action::PasteFormatting);
        h.frame(Vec::new());
        typed_slowly(&mut h, "s");
        assert!(h.note.text.ends_with(") **on x** it**s**"), "{}", h.note.text);
        // Selecting ends it too.
        let mut h = H::new("");
        h.settings.editor_select_line_first = true;
        typed_slowly(&mut h, "say ");
        h.key(Modifiers::COMMAND, Key::B);
        typed_slowly(&mut h, "hi");
        h.key(Modifiers::COMMAND, Key::A);
        typed_slowly(&mut h, "new");
        assert_eq!(h.note.text, "new");
        let mut h = H::new("");
        h.key(Modifiers::COMMAND, Key::B);
        h.ed.pending = Some(Action::Tool(Tool::Date));
        h.frame(Vec::new());
        typed_slowly(&mut h, " on");
        let c = &h.f().content;
        assert!(c.text.ends_with(" on") && c.all_have(0..c.len(), rich::BOLD), "{}", h.note.text);
        // Inside text already bold, it goes on bold.
        let mut h = H::new("");
        h.key(Modifiers::COMMAND, Key::B);
        typed_slowly(&mut h, "b *i* c");
        assert_eq!(h.note.text, "**b *i* c**");
        // Off, it is only text, and so are markers.
        let mut h = H::new("");
        h.settings.editor_format_as_you_type = false;
        typed_slowly(&mut h, "# **b**");
        assert_eq!(h.f().content.text, "# **b**");
        assert!(!h.f().content.styled());
    }

    #[test]
    fn a_marker_typed_in_an_item_or_heading_changes_its_kind() {
        for (text, typed, want) in [
            ("- a\n- ", "[ ] b", "- a\n- [ ] b"),
            ("- a\n  - ", "1. b", "- a\n  1. b"),
            ("- a\n- ", "# b", "- a\n# b"),
            ("# a", " b", "# a b"),
            ("- [ ] ", "- b", "- b"),
            // Typed again after Enter had put one: only one stays.
            ("* a\n* ", "- b", "* a\n* b"),
            ("3. a\n4. ", "4. b", "3. a\n4. b"),
            // Another number is the one wanted.
            ("1. a\n2. ", "1. b", "1. a\n2. b"),
            ("1) a\n2) ", "5. b", "1) a\n5) b"),
            ("- a\n- b\n  - c", "1. ", "- a\n1. b\n    - c"),
            ("1. a\n- b\n2. c", "1. ", "1. a\n2. b\n3. c"),
            ("1. a\n- b\n2. c", "7. ", "1. a\n7. b\n8. c"),
            ("- a\n- b\n  - c", "5. ", "- a\n5. b\n    - c"),
            ("a\n- # b", "> ", "a\n> # b"),
            ("> ", "- b", "> - b"),
            // A number starts a heading's text; a tab nests an item.
            ("## ", "1. Methods", "## 1. Methods"),
            ("- a\n\t- ", "[ ] b", "- a\n\t- [ ] b"),
        ] {
            let mut h = H::new(text);
            if !text.ends_with(' ') && text.contains('\n') {
                h.ed.rich.set_sel(Sel::caret(FieldKey::body(1), 0));
                h.frame(Vec::new());
            }
            typed_slowly(&mut h, typed);
            assert_eq!(h.note.text, want, "{typed:?} in {text:?}");
        }
        let mut h = H::new("## Plan");
        h.key(Modifiers::NONE, Key::Home);
        typed_slowly(&mut h, "# ");
        assert_eq!(h.note.text, "# Plan");
        let mut h = H::new("- # See **[plan](plan.md)**");
        h.key(Modifiers::NONE, Key::Home);
        typed_slowly(&mut h, "- ");
        assert_eq!(h.note.text, "- # See **[plan](plan.md)**");
        let mut h = H::new("1. a\n2. b\n3. c");
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(1), 0));
        h.frame(Vec::new());
        typed_slowly(&mut h, "5. ");
        assert_eq!(h.note.text, "1. a\n5. b\n6. c");
        for item in ["- b", "2. b"] {
            let mut h = H::new(&format!("1. a\n\n{item}\n\n3. c"));
            let block = h.f().doc.blocks.iter().position(|b| h.note.text[b.range.clone()].ends_with('b')).expect("b");
            h.ed.rich.set_sel(Sel::caret(FieldKey::body(block), 0));
            h.frame(Vec::new());
            typed_slowly(&mut h, "7. ");
            assert_eq!(h.note.text, "1. a\n\n7. b\n\n8. c");
        }
        // Hashes at the end of a heading show.
        let mut h = H::new("# a");
        typed_slowly(&mut h, " # b **c** ##");
        assert_eq!(h.note.text, "# a \\# b **c** \\##");
        assert_eq!(h.f().content.text, "a # b c ##");
        // Not as code.
        let mut h = H::new("- ");
        h.key(Modifiers::COMMAND, Key::E);
        typed_slowly(&mut h, "# make");
        assert_eq!(h.note.text, "- `# make`");
        let mut h = H::new("- a\n  - see **x** [plan](plan.md)");
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(1), 0));
        h.frame(Vec::new());
        typed_slowly(&mut h, "> ");
        assert_eq!(h.note.text, "- a\n  > see **x** [plan](plan.md)");
        assert_eq!(h.f().content.text, "see x plan");
    }

    #[test]
    fn tab_right_after_enter_nests_the_new_item() {
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        for frames in [vec![vec![Key::Enter, Key::Tab]], vec![vec![Key::Enter], vec![Key::Tab]]] {
            let mut h = H::new("- one");
            for keys in &frames {
                h.frame(keys.iter().map(|k| key(*k)).collect());
            }
            h.typed("two");
            h.frame(Vec::new());
            assert_eq!(h.note.text, "- one\n  - two", "{frames:?}");
        }
    }

    #[test]
    fn a_paste_after_a_style_ended_is_not_in_it() {
        let paste = |note: &str, typed: &str, pasted: &str, after: &str| {
            let mut h = H::new(note);
            typed_slowly(&mut h, typed);
            h.frame(vec![Event::Paste(pasted.into())]);
            typed_slowly(&mut h, after);
            h.note.text
        };
        assert_eq!(paste("a", " **Note:**", " read this", " now"), "a **Note:** read this now");
        assert_eq!(paste("a", " `code`", " and *this*", "x"), "a `code` and *thisx*");
        assert_eq!(paste("a", " [b](https://e.test)", "/c", "d"), "a [b](https://e.test)/cd");
        assert_eq!(paste("a", " **b**", " # 1", ""), "a **b** # 1");
        assert_eq!(paste("a", " **b**", "- c", ""), "a **b**- c");
        assert_eq!(paste("- a", " **b** ", "- c", ""), "- a **b** c");
        assert_eq!(paste("a", " **b**", " c\nd *e*\n", "f"), "a **b** c\nd *e*\nf");
        assert_eq!(paste("a", " **b**", " c\r\n- d", "e"), "a **b** c\n- de");
        assert_eq!(paste("", "**b**", "*c*", ""), "**b***c*");
        assert_eq!(paste("| a |\n| --- |", " **b**", " c|d", "e"), "| a **b** c\\|de |\n| --- |");
        // What a line shows no text for goes in too.
        assert_eq!(paste("", "**b** ", "![](c.png)", ""), "**b** ![](c.png)");
        assert_eq!(paste("", "**b** ", "see ![](c.png) *so*", ""), "**b** see ![](c.png) *so*");
        assert_eq!(paste("| a |\n| --- |", " **b** ", "`c\\|d`", ""), "| a **b** `c\\|d` |\n| --- |");
        // Text goes in after a web address without writing the line again.
        let mut h = H::new("![](c.png) __b__ https://a.test");
        h.frame(vec![Event::Paste("/*a* and *b*".into())]);
        assert_eq!(h.note.text, "![](c.png) __b__ https://a.test/*a* and *b*");
        let mut h = H::new("![](c.png) __b__ https://a.test");
        typed_slowly(&mut h, "/* and b_c");
        assert_eq!(h.note.text, "![](c.png) __b__ https://a.test/* and b_c");
        let mut h = H::new("![](c.png) __b__ https://a.test");
        h.settings.editor_paste_plain = true;
        h.frame(vec![Event::Paste("/* and *this*".into())]);
        assert_eq!(h.note.text, "![](c.png) __b__ https://a.test/* and \\*this\\*");
        // Turned off, or on, by hand.
        let mut h = H::new("a **b**");
        h.key(Modifiers::COMMAND, Key::B);
        h.frame(vec![Event::Paste(" c".into())]);
        h.typed("d");
        assert_eq!(h.note.text, "a **b** cd");
        h.typed(" ");
        h.key(Modifiers::COMMAND, Key::B);
        h.frame(vec![Event::Paste("e".into())]);
        h.typed("f");
        assert_eq!(h.note.text, "a **b** cd **ef**");
        for (key, want) in [(Key::B, "a **https://a.test b**"), (Key::E, "a `https://a.test b`")] {
            let mut h = H::new("a ");
            h.key(Modifiers::COMMAND, key);
            h.frame(vec![Event::Paste("https://a.test".into())]);
            typed_slowly(&mut h, " b");
            assert_eq!(h.note.text, want);
        }
        let mut h = H::new("**ab cd**");
        back(&mut h, 2);
        h.key(Modifiers::COMMAND, Key::B);
        h.frame(vec![Event::Paste("x\ny".into())]);
        assert_eq!(h.note.text, "**ab** x\ny**cd**");
    }

    #[test]
    fn an_address_typed_before_a_link_leaves_it_alone() {
        let typed = |after: &str, text: &str| {
            let mut h = H::new(after);
            h.ed.rich.select_spots(Spot::new(FieldKey::body(0), 0), Spot::new(FieldKey::body(0), 0));
            h.frame(Vec::new());
            typed_slowly(&mut h, text);
            h.frame(Vec::new());
            h.note.text.clone()
        };
        // As in front of a space, once there is one.
        for text in ["https://x.co", "https://x.co/*a*", "**https://x.co**/b", "see **https://x.co**", "http://a.b?u=https://c.d_e"] {
            for touched in ["[link](a.md)", "`code`", "![pic](a.png) z"] {
                let far = typed(&format!(" {touched}"), text);
                let near = typed(touched, &format!("{text} "));
                let shown = |s: &str| Doc::parse(s).rich(FieldKey::body(0)).content;
                assert!(shown(&near).same(&shown(&far)), "{near:?}, not {far:?}");
                assert!(!near.contains("\\://"), "{near:?}");
                assert!(typed(touched, text).ends_with(touched), "{text}");
            }
        }
        // Nor once what it touches has lost its style.
        let mut h = H::new("https\\://x.co**bold**");
        h.ed.rich.select_spots(Spot::new(FieldKey::body(0), 12), Spot::new(FieldKey::body(0), 16));
        h.frame(Vec::new());
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "https://x.cobold");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "https\\://x.co**bold**");
        // One pasted as text over its link stays text.
        for after in ["z", "https\\://y.co[link](a.md)"] {
            let mut h = H::new(&format!("see https://x.co {after}"));
            h.ed.rich.select_spots(Spot::new(FieldKey::body(0), 4), Spot::new(FieldKey::body(0), 16));
            h.frame(Vec::new());
            h.frame(vec![Event::Paste("https\\://x.co".into())]);
            assert_eq!(h.note.text, format!("see https\\://x.co {after}"));
        }
        // A picture on its way to a place in between still goes there.
        for (key, new) in [(Key::Space, " "), (Key::Enter, "\n")] {
            let mut h = H::new("a\nhttps\\://x_y.co[link](a.md)");
            let mark = h.ed.marks.add(&h.note.text, 14, crate::notes::images::marks::Gravity::Before, 1);
            h.ed.rich.select_spots(Spot::new(FieldKey::body(1), 14), Spot::new(FieldKey::body(1), 14));
            h.frame(Vec::new());
            if key == Key::Space { h.typed(" ") } else { h.key(Modifiers::NONE, key) }
            h.frame(Vec::new());
            assert_eq!(h.note.text, format!("a\nhttps://x_y.co{new}[link](a.md)"));
            assert_eq!(h.ed.marks.get(mark), Some((13, false)));
            h.key(Modifiers::COMMAND, Key::Z);
            h.frame(Vec::new());
            assert_eq!((h.note.text.as_str(), h.ed.marks.get(mark)), ("a\nhttps\\://x_y.co[link](a.md)", Some((14, false))));
        }
    }

    #[test]
    fn pictures_stay_when_the_text_beside_them_goes() {
        // `|` where the selection starts and ends.
        let after = |text: &str, act: &dyn Fn(&mut H)| {
            let mut h = H::new(&text.replace('|', ""));
            let ends: Vec<usize> = text.match_indices('|').enumerate().map(|(i, (at, _))| at - i).collect();
            let at = |h: &H, i: usize| match h.f().doc.locate(ends[i]) {
                Caret::Field(key, at) => Spot::new(key, at),
                _ => panic!("a place in the text"),
            };
            let (a, b) = (at(&h, 0), at(&h, 1));
            h.ed.rich.select_spots(a, b);
            h.frame(Vec::new());
            act(&mut h);
            let new = h.note.text.clone();
            h.key(Modifiers::COMMAND, Key::Z);
            assert_eq!(h.note.text, text.replace('|', ""), "undone");
            new
        };
        let key = |k: Key| move |h: &mut H| h.key(Modifiers::NONE, k);
        let paste = |s: &'static str| move |h: &mut H| h.frame(vec![Event::Paste(s.into())]);
        let all = |text: &str| {
            let cut = |h: &mut H| h.frame(vec![Event::Cut]);
            let typed = |h: &mut H| typed_slowly(h, "cd");
            [
                after(text, &key(Key::Backspace)),
                after(text, &cut),
                after(text, &key(Key::Enter)),
                after(text, &typed),
                after(text, &paste("p")),
                after(text, &paste("- p\n- q")),
            ]
        };
        // Alone they are on a line of their own, beside an empty one.
        let (up, low) = ("![](a.png)\n", "\n![](a.png)");
        assert_eq!(all("|b|![](a.png)"), [low, low, low, "cd![](a.png)", "p![](a.png)", "- p\n- q\n![](a.png)"]);
        assert_eq!(all("![](a.png)|b|"), [up, up, up, "![](a.png)cd", "![](a.png)p", "![](a.png)\n- p\n- q"]);
        assert_eq!(all("|x\ny| ![](a.png)"), [low, low, "\n\n![](a.png)", "cd\n![](a.png)", "p\n![](a.png)", "- p\n- q\n![](a.png)"]);
        assert_eq!(all(" |x\ny| ![](a.png)"), all("|x\ny| ![](a.png)"));
        assert_eq!(all(" ![](a.png)|x\ny|"), [up, up, "![](a.png)\n\n", "![](a.png)\ncd", "![](a.png)\np", "![](a.png)\n- p\n- q"]);
        // Backspace held in front of one doesn't reach it, and typing goes on
        // where the text was, also right away.
        for (text, held) in [("ab![](a.png)", low), ("z\nab![](a.png)", "z\n![](a.png)")] {
            let mut h = H::new(text);
            let end = Spot::new(FieldKey::body(text.lines().count() - 1), 2);
            h.ed.rich.select_spots(end, end);
            h.frame(Vec::new());
            for _ in 0..3 {
                h.key(Modifiers::NONE, Key::Backspace);
            }
            assert_eq!(h.note.text, held);
        }
        let mut h = H::new("b![](a.png)");
        let end = Spot::new(FieldKey::body(0), 1);
        h.ed.rich.select_spots(end, end);
        h.frame(Vec::new());
        h.frame(vec![press(Key::Backspace, Modifiers::NONE)]);
        h.frame(vec![Event::Text("c".into())]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "c\n![](a.png)");
        // Below one too, with keys in the same frame or one a frame.
        let keys = || [press(Key::Backspace, Modifiers::NONE), press(Key::Enter, Modifiers::NONE), Event::Text("d".into())];
        for at_once in [true, false] {
            let mut h = H::new("![](a.png)b\nzz");
            h.ed.rich.select_spots(end, end);
            h.frame(Vec::new());
            if at_once {
                h.frame(keys().into());
            } else {
                keys().into_iter().for_each(|e| h.frame(vec![e]));
            }
            (0..4).for_each(|_| h.frame(Vec::new()));
            assert_eq!(h.note.text, "![](a.png)\n\nd\nzz", "at once: {at_once}");
        }
        // Also text right after a key that leaves the caret on the picture.
        let mut h = H::new("- ![](a.png)b");
        h.ed.rich.select_spots(end, end);
        h.frame(Vec::new());
        h.frame(vec![press(Key::Backspace, Modifiers::NONE), press(Key::Backspace, Modifiers::NONE), Event::Text("d".into())]);
        (0..4).for_each(|_| h.frame(Vec::new()));
        assert_eq!(h.note.text, "![](a.png)\nd");
    }

    #[test]
    fn a_web_address_takes_styles() {
        for (note, key, want) in [
            ("https://a.test", Key::B, "**https://a.test**"),
            ("(see https://a.test)", Key::I, "*(see https://a.test)*"),
            ("**https://a.test**", Key::B, "https://a.test"),
            ("see https://a.test", Key::E, "`see https://a.test`"),
        ] {
            let mut h = H::new(note);
            h.key(Modifiers::COMMAND, Key::A);
            h.key(Modifiers::COMMAND, key);
            assert_eq!(h.note.text, want);
        }
        // One with marks of its own.
        for (typed, want) in [
            ("*https://a.test/*", "*https://a.test/*"),
            ("*https://a.test/*/b c", "\\*https://a.test/*/b c"),
            ("**https://a.test**, b", "**https://a.test**, b"),
            ("`https://a.test`-b", "`https://a.test`-b"),
            ("*see https://a.test/b*c d", "\\*see https://a.test/b*c d"),
            ("*see https://a.test/*.js", "\\*see https://a.test/*.js"),
            ("**see https://a.test/**.js", "\\*\\*see https://a.test/**.js"),
            ("**see https://a.test/**. So", "**see https://a.test/**. So"),
            ("**https://a.test**'s b", "**https://a.test**'s b"),
            ("a _b https://a.test/_?c=d", "a \\_b https://a.test/_?c=d"),
        ] {
            let mut h = H::new("");
            typed_slowly(&mut h, typed);
            assert_eq!(h.note.text, want);
            assert!(h.f().content.text.contains("https://a.test"));
            let mut h = H::new("");
            h.typed(typed);
            assert_eq!(h.note.text.replace('\\', ""), want.replace('\\', ""), "typed in one frame");
        }
        let mut h = H::new("a ");
        h.key(Modifiers::COMMAND, Key::B);
        typed_slowly(&mut h, "https://a.test/b c");
        assert_eq!(h.note.text, "a **https://a.test/b c**");
    }

    #[test]
    fn a_style_typed_in_a_link_follows_the_link() {
        // It becomes a link with a text of its own.
        let mut h = H::new("[[my site]]");
        back(&mut h, 5);
        h.key(Modifiers::COMMAND, Key::I);
        h.typed("|");
        h.typed("x");
        assert_eq!(h.f().content.attr.iter().filter(|a| a.link == h.f().content.attr[0].link).count(), h.f().content.len(), "{}", h.note.text);
        // It is taken away.
        let mut h = H::new("[my site](https://a.test)");
        back(&mut h, 5);
        h.key(Modifiers::COMMAND, Key::I);
        h.typed("n");
        assert_eq!(h.f().content.text, "myn site");
        assert!(h.f().content.attr.iter().all(|a| a.link.is_some()), "{}", h.note.text);
    }

    #[test]
    fn the_toolbar_shows_what_is_on() {
        let mut h = H::new("## a **b** c\n- one\n- **two**\n\n- [t](u)");
        let mut on = |sel: Sel| {
            h.ed.rich.set_sel(sel);
            h.frame(Vec::new());
            h.f().styles_on()
        };
        let body = |b, r| Sel::field(FieldKey::body(b), r);
        assert_eq!(on(body(0, 0..5)), toolbar::On { level: 2, ..Default::default() });
        assert_eq!(on(body(0, 2..3)), toolbar::On { level: 2, marks: rich::BOLD, ..Default::default() });
        assert_eq!(on(body(1, 1..1)).list, Some(List::Bullet));
        assert_eq!(on(body(2, 1..1)).marks, rich::BOLD);
        assert_eq!(on(body(4, 0..0)), toolbar::On { list: Some(List::Bullet), ..Default::default() });
        let span = |a, b| Sel { focus: Focus::Span(Span::new(Spot::new(FieldKey::body(a), 0), Spot::new(FieldKey::body(b), 3))), range: 0..0, back: false };
        assert_eq!(on(span(1, 2)), toolbar::On { list: Some(List::Bullet), ..Default::default() });
        assert_eq!(on(span(2, 3)), toolbar::On { list: Some(List::Bullet), marks: rich::BOLD, ..Default::default() });
        assert_eq!(on(span(0, 1)), toolbar::On::default());
        // A line the selection only reaches the start of doesn't count, as
        // a click on the button leaves it alone.
        let short = Span::new(Spot::new(FieldKey::body(0), 0), Spot::new(FieldKey::body(1), 0));
        assert_eq!(on(Sel { focus: Focus::Span(short), range: 0..0, back: false }), toolbar::On { level: 2, ..Default::default() });
        // Turned on for what is typed next.
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(3), 0));
        h.frame(Vec::new());
        h.key(Modifiers::COMMAND, Key::I);
        assert_eq!(h.f().styles_on().marks, rich::ITALIC);
    }

    #[test]
    fn headings_lists_and_checkboxes_edit_like_a_word_processor() {
        let mut h = H::new("- milk");
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "- milk\n- ");
        h.typed("eggs");
        assert_eq!(h.note.text, "- milk\n- eggs");
        // Enter on an empty item ends the list.
        h.key(Modifiers::NONE, Key::Enter);
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "- milk\n- eggs\n");
        // Markdown typed at the start of a line becomes formatting...
        h.typed("## ");
        assert_eq!(h.note.text, "- milk\n- eggs\n## ");
        h.typed("Shopping");
        assert_eq!(h.note.text, "- milk\n- eggs\n## Shopping");
        // ...and undo turns it back into the characters typed.
        let mut h = H::new("");
        h.typed("[ ] ");
        assert_eq!(h.note.text, "- [ ] ");
        h.typed("read chapter 4");
        // Clicking the checkbox ticks it.
        let center = {
            let f = h.f();
            let g = &f.geo[0];
            let row = g.fields[0].text.y + g.fields[0].galley.rows[0].rect().center().y;
            let Deco::Line { indent, marker_w, .. } = g.deco else { panic!("a line") };
            f.origin + vec2(indent + marker_w * 0.45, g.top + row)
        };
        h.click_at(center);
        assert_eq!(h.note.text, "- [x] read chapter 4");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "- [ ] read chapter 4");
        // Backspace at the start of an item removes its marker first.
        h.key(Modifiers::COMMAND, if crate::shortcuts::MAC { Key::ArrowUp } else { Key::Home });
        h.key(Modifiers::NONE, Key::Backspace);
        assert_eq!(h.note.text, "read chapter 4");
    }

    /// The bullet and indent of a line as laid out.
    fn bullet(h: &H, block: usize) -> (Bullet, f32) {
        match h.f().geo[block].deco {
            Deco::Line { marker: Marker::Bullet(bullet), indent, .. } => (bullet, indent),
            _ => panic!("a bullet"),
        }
    }

    #[test]
    fn tab_moves_list_items_in_and_out_with_the_ones_under_them() {
        let mut h = H::new("- milk\n- fruit\n  - apples\n- bread");
        // Anywhere in the item, and the caret stays where it is in the text.
        h.click_end(FieldKey::body(1));
        h.key(Modifiers::NONE, Key::ArrowLeft);
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "- milk\n  - fruit\n    - apples\n- bread");
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(1), 4));
        let shown: Vec<_> = (0..4).map(|i| bullet(&h, i).0).collect();
        assert_eq!(shown, [Bullet::Disc, Bullet::Circle, Bullet::Square, Bullet::Disc]);
        // It is as far in as an item can be under the one above.
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "- milk\n  - fruit\n    - apples\n- bread");
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.note.text, "- milk\n- fruit\n  - apples\n- bread");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "- milk\n  - fruit\n    - apples\n- bread");
        // To-dos keep their tick, numbers count again.
        let mut h = H::new("- [ ] pack\n- [x] charger");
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "- [ ] pack\n  - [x] charger");
        let mut h = H::new("1. one\n2. two\n3. three");
        h.click_end(FieldKey::body(1));
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "1. one\n    1. two\n2. three");
    }

    #[test]
    fn enter_on_an_empty_nested_item_goes_out_a_level() {
        let mut h = H::new("1. one\n    - two");
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "1. one\n    - two\n    - ");
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "1. one\n    - two\n2. ");
        h.typed("three");
        assert_eq!(h.note.text, "1. one\n    - two\n2. three");
        h.key(Modifiers::NONE, Key::Enter);
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "1. one\n    - two\n2. three\n");
    }

    #[test]
    fn lists_look_as_chosen_and_the_file_stays_plain() {
        let text = "- a\n  - b\n    - c\n      - d\n- [x] e";
        let mut h = H::new(text);
        let step = h.settings.editor_font_size * crate::notes::bullets::ListLook::STEP;
        let close = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(close(bullet(&h, 0).1, 0.0) && close(bullet(&h, 1).1, step) && close(bullet(&h, 3).1, step * 3.0));
        h.settings.editor_bullets = Bullets([Bullet::Star, Bullet::Dash, Bullet::Arrow]);
        h.settings.editor_list_indent = 200;
        h.frame(Vec::new());
        let shown: Vec<_> = (0..4).map(|i| bullet(&h, i).0).collect();
        assert_eq!(shown, [Bullet::Star, Bullet::Dash, Bullet::Arrow, Bullet::Star]);
        assert!(close(bullet(&h, 1).1, step * 2.0));
        assert_eq!(h.note.text, text);
        // A finished item is crossed out unless Settings says otherwise.
        let crossed = |h: &H| h.f().geo[4].fields[0].galley.job.sections.iter().any(|s| s.format.strikethrough.width > 0.0);
        assert!(crossed(&h));
        h.settings.editor_cross_out = false;
        h.frame(Vec::new());
        assert!(!crossed(&h));
    }

    #[test]
    fn choosing_a_bullet_style_makes_plain_lines_bullets_only() {
        let mut h = H::new("eggs");
        run(&mut h, Action::Make(List::Bullet));
        assert_eq!(h.note.text, "- eggs");
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(0), 4));
        // Unlike the button, choosing again doesn't take the bullet away.
        run(&mut h, Action::Make(List::Bullet));
        assert_eq!(h.note.text, "- eggs");
        for kept in ["1. eggs", "- [x] eggs", "# Eggs", "> eggs"] {
            let mut h = H::new(kept);
            run(&mut h, Action::Make(List::Bullet));
            assert_eq!(h.note.text, kept);
        }
        let mut h = H::new("eggs");
        run(&mut h, Action::Make(List::Task));
        assert_eq!(h.note.text, "- [ ] eggs");
    }

    #[test]
    fn shortcuts_typed_at_a_line_start_undo_to_their_characters() {
        let mut h = H::new("");
        h.typed("1. ");
        assert_eq!(h.note.text, "1. ");
        assert!(h.f().doc.line(0).is_some_and(|p| p.style.list == Some(List::Number)));
        h.key(Modifiers::COMMAND, Key::Z);
        // The literal characters, kept as text.
        assert_eq!(h.f().doc.rich(FieldKey::body(0)).content.text, "1. ");
        assert!(h.f().doc.line(0).is_some_and(|p| p.style == LineStyle::default()));
    }

    #[test]
    fn bold_applies_to_the_selection_or_the_next_typed_text() {
        let mut h = H::new("make bold");
        let events: Vec<Event> = (0..4).map(|_| press(Key::ArrowLeft, Modifiers::SHIFT)).collect();
        h.frame_with(events, Modifiers::SHIFT);
        h.frame(Vec::new());
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "make **bold**");
        h.key(Modifiers::COMMAND, Key::B);
        assert_eq!(h.note.text, "make bold");
        // At the end of a line: what's typed next is bold.
        h.key(Modifiers::NONE, Key::ArrowRight);
        h.typed(" ");
        h.key(Modifiers::COMMAND, Key::B);
        h.typed("now");
        assert_eq!(h.note.text, "make bold **now**");
    }

    #[test]
    fn enter_and_backspace_split_and_join_lines() {
        let mut h = H::new("Mitosis has four phases");
        // Before "four".
        for _ in 0..11 {
            h.key(Modifiers::NONE, Key::ArrowLeft);
        }
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "Mitosis has \nfour phases");
        h.key(Modifiers::NONE, Key::Backspace);
        assert_eq!(h.note.text, "Mitosis has four phases");
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(0), 12));
    }

    #[test]
    fn switching_modes_keeps_the_text_and_the_caret() {
        let mut h = H::new("# Notes\n\n**Key** idea: osmosis");
        h.typed("!");
        assert_eq!(h.note.text, "# Notes\n\n**Key** idea: osmosis!");
        h.settings.editor_markdown = true;
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(h.note.text, "# Notes\n\n**Key** idea: osmosis!");
        h.frame(vec![Event::Text("?".into())]);
        assert_eq!(h.note.text, "# Notes\n\n**Key** idea: osmosis!?");
        h.settings.editor_markdown = false;
        h.frame(Vec::new());
        h.frame(Vec::new());
        h.typed(".");
        assert_eq!(h.note.text, "# Notes\n\n**Key** idea: osmosis!?.");
        // Each mode's history starts over: undo can't reach across the switch.
        h.key(Modifiers::COMMAND, Key::Z);
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "# Notes\n\n**Key** idea: osmosis!?");
    }

    #[test]
    fn copy_cut_and_paste_keep_markdown_where_it_matters() {
        let mut h = H::new("a **b** c");
        h.key(Modifiers::COMMAND, Key::A);
        assert_eq!(h.sel(), Sel::field(FieldKey::body(0), 0..5));
        h.frame(vec![Event::Cut]);
        assert_eq!(h.note.text, "");
        h.frame(vec![Event::Paste("one\n- two".into())]);
        assert_eq!(h.note.text, "one\n- two");
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(1), 3));
        // A web address pasted over selected text links it.
        let mut h = H::new("syllabus");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![Event::Paste("https://example.edu/bio".into())]);
        assert_eq!(h.note.text, "[syllabus](https://example.edu/bio)");
    }

    /// Another app copied `text`, formatted as `html`.
    pub(super) fn copy_elsewhere(html: &str, text: &str) -> Event {
        clipboard::COPIED.set(Some((html.into(), text.into())));
        Event::Paste(text.into())
    }

    pub(super) const PLAIN: Modifiers = Modifiers { shift: true, ..Modifiers::COMMAND };

    #[test]
    fn a_paste_too_large_for_a_note_leaves_the_selection() {
        let mut h = H::new("one\n\ntwo");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![Event::Paste("x\n".repeat((1 << 20) + 1))]);
        assert!(h.note.text == "one\n\ntwo", "{} bytes", h.note.text.len());
        // It only doesn't fit once its symbols are escaped.
        h.frame_with(vec![Event::Paste("*a*\n".repeat(400_000))], PLAIN);
        assert!(h.note.text == "one\n\ntwo", "{} bytes", h.note.text.len());
        assert!(matches!(h.sel().focus, Focus::Span(_)));
        h.frame(vec![Event::Paste("three".into())]);
        assert_eq!(h.note.text, "three");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "one\n\ntwo");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "one\n\ntwo", "nothing before it");
    }

    #[test]
    fn pastes_keep_their_formatting_or_leave_it_out() {
        let rich = copy_elsewhere("<h2>Plan</h2><ul><li><b>Bold</b></li><li>1 * 2 * 3</li></ul>", "Plan\n\nBold\n1 * 2 * 3");
        let shown = |plain: bool, modifiers: Modifiers| {
            let mut h = H::new("");
            h.settings.editor_paste_plain = plain;
            h.frame_with(vec![rich.clone()], modifiers);
            h.frame(Vec::new());
            h.typed("!");
            let text = h.note.text.clone();
            h.key(Modifiers::COMMAND, Key::Z);
            h.key(Modifiers::COMMAND, Key::Z);
            assert_eq!(h.note.text, "", "typing and the paste are a step each");
            text
        };
        let formatted = "## Plan\n\n- **Bold**\n- 1 * 2 * 3!";
        let plain = "Plan\n\nBold\n1 * 2 * 3!";
        assert_eq!(shown(false, Modifiers::COMMAND), formatted);
        assert_eq!(shown(false, PLAIN), plain);
        // The setting swaps them.
        assert_eq!(shown(true, Modifiers::COMMAND), plain);
        assert_eq!(shown(true, PLAIN), formatted);
        // Shift+Insert is a paste like any other.
        assert_eq!(shown(false, Modifiers::SHIFT), formatted);

        // Markdown pasted as plain text shows its marks.
        let mut h = H::new("- a");
        h.frame_with(vec![Event::Paste("# *b*\n[c](https://d.e)".into())], PLAIN);
        assert_eq!(h.note.text, "- a# \\*b\\*\n- \\[c\\](https://d.e)");
        // The keys can be up again when the frame runs.
        let up = |key| Event::Key { key, modifiers: Modifiers::NONE, physical_key: None, pressed: false, repeat: false };
        let mut h = H::new("");
        h.frame(vec![Event::Paste("*b*".into()), up(Key::ShiftLeft), up(if cfg!(target_os = "macos") { Key::SuperLeft } else { Key::ControlLeft })]);
        assert_eq!(h.note.text, "\\*b\\*");
        // Behind typing the paste waits a frame, and is still a plain one.
        let mut h = H::new("");
        h.frame_with(vec![Event::Text("x".into()), Event::Paste("*b*".into()), Event::Paste("*c*".into())], PLAIN);
        h.frame(Vec::new());
        h.frame(vec![Event::Paste("*d*".into())]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "x\\*b\\*\\*c\\**d*");
    }

    #[test]
    fn formatted_pastes_fit_where_they_go() {
        let paste = |note: &str, block: usize, html: &str, text: &str| {
            let mut h = H::new(note);
            let end = h.f().doc.blocks[block].range.end;
            let at = note[..end].chars().count();
            jump_to(&mut h.ed, at);
            h.frame(Vec::new());
            h.frame(vec![copy_elsewhere(html, text)]);
            h.note.text
        };
        // Code stays the text it is; a cell stays one line.
        assert_eq!(paste("```\na\n```", 0, "<b>b</b>", "b"), "```\nab\n```");
        assert_eq!(paste("| a |\n| --- |", 0, "<p><b>b</b></p><p>c|d</p>", "b\nc|d"), "| a**b** c\\|d |\n| --- |");
        // After a divider it starts a line.
        assert_eq!(paste("---", 0, "<i>b</i>", "b"), "---\n*b*");
        // Another app's clipboard that has changed since.
        clipboard::COPIED.set(Some(("<b>old</b>".into(), "old".into())));
        let mut h = H::new("");
        h.frame(vec![Event::Paste("new".into())]);
        assert_eq!(h.note.text, "new");
        // Over several lines, in one step.
        let mut h = H::new("one\ntwo\nthree");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![copy_elsewhere("<s>x</s>", "x")]);
        assert_eq!(h.note.text, "~~x~~");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "one\ntwo\nthree");
    }

    const CLEAR: Action = Action::Tool(Tool::ClearFormatting);
    /// Settings > Notes > Text highlighting, as `AppState::sync_markdown`
    /// follows it.
    fn highlighting(h: &mut H, on: bool) {
        if crate::notes::markdown::set_highlighting(on) {
            h.ed.read_again();
        }
        h.frame(Vec::new());
    }

    #[test]
    fn a_highlight_stays_when_the_spaces_around_it_go() {
        for (note, caret, want) in [("x ==a b== y", 10, "x ==a b==y"), ("x ==a b==y", 2, "x==a b==y")] {
            let mut h = H::new(note);
            jump_to(&mut h.ed, caret);
            h.frame(Vec::new());
            h.key(Modifiers::NONE, Key::Backspace);
            h.frame(Vec::new());
            assert_eq!(h.note.text, want);
        }
    }

    #[test]
    fn without_highlighting_equals_signs_stay_as_written() {
        let note = "if a==b and c==d, ==**mark** me==\n==start== \\==x\\==\n\n| ==a== | b |\n| --- | --- |\n| ==c== | d |\n`x==y`\n";
        let mut h = H::new(note);
        let shown = |h: &H, block: usize| h.ed.rich.doc.rich(FieldKey::body(block)).content;
        assert_eq!(shown(&h, 1).text, "start ==x==");
        assert!(shown(&h, 1).attr[0].has(rich::MARK));
        highlighting(&mut h, false);
        assert_eq!(shown(&h, 0).text, "if a==b and c==d, ==mark me==");
        assert!(shown(&h, 0).attr.iter().all(|a| !a.has(rich::MARK)));
        assert_eq!(shown(&h, 1).text, "==start== ==x==");
        assert_eq!(h.note.text, note, "nothing in the file changes");

        // Typing in those lines, and styling them, keeps their signs plain.
        jump_to(&mut h.ed, "if a==b".chars().count());
        h.frame(Vec::new());
        typed_slowly(&mut h, "2 ==new== ");
        assert!(h.note.text.starts_with("if a==b2 ==new==  and c==d, ==**mark** me==\n"), "{}", h.note.text);
        jump_to(&mut h.ed, h.note.text.find("start").unwrap() + 1);
        h.frame(Vec::new());
        run(&mut h, Action::Tool(Tool::Highlight));
        assert!(h.note.text.contains("\n==start== \\==x"), "the tool is off: {}", h.note.text);
        let before = h.note.text.clone();
        for markdown in [false, true, false] {
            h.settings.editor_markdown = markdown;
            h.frame(Vec::new());
            h.frame_with(vec![press(Key::H, Modifiers::COMMAND | Modifiers::SHIFT)], Modifiers::COMMAND | Modifiers::SHIFT);
            h.frame(Vec::new());
            assert_eq!(h.note.text, before, "its keys are not Backspace");
        }
        jump_to(&mut h.ed, h.note.text.find("start").unwrap() + 1);
        h.frame(Vec::new());
        run(&mut h, Action::Tool(Tool::Bold));
        assert!(h.note.text.contains("**"), "{}", h.note.text);
        assert!(!h.note.text.contains("\\=\\=s") && !h.note.text.contains("t\\="), "{}", h.note.text);
        run(&mut h, Action::Tool(Tool::Bold));

        highlighting(&mut h, true);
        let line = shown(&h, 1);
        assert!(line.text.starts_with("start") && line.attr[..5].iter().all(|a| a.has(rich::MARK)), "{}", h.note.text);
    }

    const PAINTER: Action = Action::Tool(Tool::Painter);

    #[test]
    fn clearing_leaves_plain_text() {
        // The selection, and its line's heading.
        let mut h = H::new("## a **b *c* ==d==** `e`\nnext");
        h.click_end(FieldKey::body(0));
        h.key(Modifiers { shift: true, ..Modifiers::COMMAND }, if cfg!(target_os = "macos") { Key::ArrowLeft } else { Key::Home });
        for _ in 0..12 {
            h.key(Modifiers::SHIFT, Key::ArrowLeft);
        }
        run(&mut h, CLEAR);
        assert_eq!(h.note.text, "a b c d e\nnext");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "## a **b *c* ==d==** `e`\nnext", "one step");
        // Everything: links, lists and code stay as they are.
        let note = "# *T*\n\n- **[a](b.md)** x\n1. ~~n~~\n\n| **h** |\n| --- |\n| *c* |\n\n```\n**k**\n```\n> ***q***";
        let mut h = H::new(note);
        h.key(Modifiers::COMMAND, Key::A);
        h.key(Modifiers::COMMAND, Key::Backslash);
        assert_eq!(h.note.text, "T\n\n- [a](b.md) x\n1. n\n\n| h |\n| --- |\n| c |\n\n```\n**k**\n```\n> q");
        h.settings.clear_lists = true;
        h.settings.clear_links = true;
        h.frame(vec![press(Key::Backslash, Modifiers::COMMAND)]);
        assert_eq!(h.note.text, "T\n\na x\nn\n\n| h |\n| --- |\n| c |\n\n```\n**k**\n```\nq");
        h.key(Modifiers::COMMAND, Key::Z);
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, note);
        h.settings = Settings { clear_headings: false, ..Settings::default() };
        h.key(Modifiers::COMMAND, Key::A);
        h.key(Modifiers::COMMAND, Key::Backslash);
        assert!(h.note.text.starts_with("# T\n\n- [a]"), "{}", h.note.text);
    }

    #[test]
    fn clearing_at_a_caret_reaches_its_word_or_what_is_typed() {
        let mut h = H::new("**one two** x");
        h.click_end(FieldKey::body(0));
        for _ in 0..2 {
            h.key(Modifiers::NONE, Key::ArrowLeft);
        }
        run(&mut h, CLEAR);
        assert_eq!(h.note.text, "**one two** x", "after a word only what is typed next is plain");
        h.typed("!");
        assert_eq!(h.note.text, "**one two**! x");
        h.key(Modifiers::NONE, Key::ArrowLeft);
        h.key(Modifiers::NONE, Key::ArrowLeft);
        run(&mut h, CLEAR);
        assert_eq!(h.note.text, "**one** two! x");
    }

    #[test]
    fn the_painter_gives_what_it_picked_up_to_the_text_selected_next() {
        let on = |h: &H| h.ed.painter.on();
        let word = |h: &H, block: usize, offset: f32| h.field_pos(FieldKey::body(block), vec2(offset, 8.0));
        let mut h = H::new("***one*** two\n## head\n- three four\nfive");
        // Picked up with a caret in a word, painted by clicking another.
        h.click_at(word(&h, 0, 8.0));
        run(&mut h, PAINTER);
        assert!(on(&h));
        h.click_at(word(&h, 2, 8.0));
        h.frame(Vec::new());
        assert_eq!(h.note.text, "***one*** two\n## head\n- ***three*** four\nfive");
        assert!(!on(&h), "once");
        h.click_at(word(&h, 2, 60.0));
        h.frame(Vec::new());
        assert!(h.note.text.ends_with("- ***three*** four\nfive"), "{}", h.note.text);
        // A heading goes to the line, until the painter is put down.
        h.click_at(word(&h, 1, 8.0));
        run(&mut h, Action::KeepPainting);
        h.click_at(word(&h, 3, 8.0));
        h.frame(Vec::new());
        h.click_at(word(&h, 0, 8.0));
        h.frame(Vec::new());
        assert_eq!(h.note.text, "## one two\n## head\n- ***three*** four\n## five");
        h.key(Modifiers::NONE, Key::Escape);
        assert!(!on(&h) && h.ed.focused);
        // The painter again turns it off.
        run(&mut h, PAINTER);
        assert!(on(&h));
        run(&mut h, PAINTER);
        assert!(!on(&h));
    }

    #[test]
    fn formatting_is_copied_and_pasted_with_the_keys() {
        let mut h = H::new("- [x] ~~done~~\n\n**a** b\n# c");
        h.click_at(h.field_pos(FieldKey::body(0), vec2(10.0, 8.0)));
        let keys = Modifiers { alt: true, ..Modifiers::COMMAND };
        h.key(keys, Key::C);
        h.click_end(FieldKey::body(2));
        h.key(Modifiers::SHIFT, Key::ArrowUp);
        h.key(Modifiers::SHIFT, Key::ArrowUp);
        // Into another place: whole lines, with their list.
        h.click_end(FieldKey::body(3));
        h.key(Modifiers::SHIFT, Key::ArrowUp);
        h.key(Modifiers::SHIFT, Key::Home);
        h.key(keys, Key::V);
        assert_eq!(h.note.text, "- [x] ~~done~~\n\n- [ ] ~~a b~~\n- [ ] ~~c~~");
        h.key(Modifiers::COMMAND, Key::Z);
        h.settings.paint_lines = false;
        h.key(keys, Key::V);
        assert_eq!(h.note.text, "- [x] ~~done~~\n\n~~a b~~\n# ~~c~~");
    }

    #[test]
    fn what_a_note_copied_pastes_as_its_text() {
        let mut h = H::new("## *a*\n- b");
        h.key(Modifiers::COMMAND, Key::A);
        h.frame(vec![Event::Copy]);
        // Also into another note.
        h.ed.on_note_opened();
        h.note.text.clear();
        h.ed.focus_body = true;
        h.frame(Vec::new());
        h.frame(Vec::new());
        h.frame_with(vec![Event::Paste("## *a*\n- b".into())], PLAIN);
        assert_eq!(h.note.text, "a\nb");
    }

    #[test]
    fn select_all_can_take_the_line_first() {
        let mut h = H::new("one\ntwo");
        h.settings.editor_select_line_first = true;
        h.key(Modifiers::COMMAND, Key::A);
        assert_eq!(h.sel(), Sel::field(FieldKey::body(1), 0..3));
        h.key(Modifiers::COMMAND, Key::A);
        assert_eq!(h.f().selected(), [(FieldKey::body(0), 0..3), (FieldKey::body(1), 0..3)]);
        assert!(h.ed.focused);
        h.key(Modifiers::NONE, Key::Backspace);
        assert_eq!(h.note.text, "");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "one\ntwo");
    }

    #[test]
    fn provisional_input_method_text_is_written_only_when_committed() {
        let mut h = H::new("x");
        h.frame(vec![Event::Ime(egui::ImeEvent::Preedit { text: "に".into(), active_range_chars: None })]);
        assert!(h.ed.composing);
        assert_eq!(h.note.text, "x");
        h.frame(vec![Event::Ime(egui::ImeEvent::Commit("日".into()))]);
        h.frame(Vec::new());
        assert!(!h.ed.composing);
        assert_eq!(h.note.text, "x日");
    }

    #[test]
    fn pictures_and_links_open_and_web_pictures_are_never_fetched() {
        let mut h = H::new("![chart](https://example.com/c.png)\n\n[[Week 2|last week]]");
        // A web picture is its label, never fetched; a double-click opens
        // its address in the browser.
        assert!(matches!(&h.f().geo[0].deco, Deco::Pictures));
        let tile = h.f().geo[0].tiles.first().map(|t| (t.label.is_some(), t.rect)).expect("a label");
        assert!(tile.0);
        let at = h.f().origin + vec2(tile.1.center().x, h.f().geo[0].top + tile.1.center().y);
        h.click_at(at);
        h.click_at(at);
        assert_eq!(h.opened, ["https://example.com/c.png"]);
        h.opened.clear();
        // Cmd+click follows a link in a line that isn't being edited.
        let pos = h.field_pos(FieldKey::body(2), vec2(4.0, 6.0));
        h.frame_with(
            vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::COMMAND }],
            Modifiers::COMMAND,
        );
        h.frame_with(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::COMMAND }], Modifiers::COMMAND);
        assert_eq!(h.opened, ["Week 2"]);
    }

    #[test]
    fn find_counts_only_what_formatted_view_shows() {
        let mut h = H::new("see [notes](https://notes.example) and notes");
        h.key(Modifiers::COMMAND, Key::F);
        h.frame(vec![Event::Text("notes".into())]);
        h.frame(Vec::new());
        // The address inside the link isn't text the note shows.
        assert_eq!(h.ed.find.hits().len(), 2);
    }

    #[test]
    fn find_keeps_marking_matches_in_the_line_being_edited() {
        let mut h = H::new("buy milk\nand more milk");
        h.key(Modifiers::COMMAND, Key::F);
        h.frame(vec![Event::Text("milk".into())]);
        h.frame(Vec::new());
        assert_eq!(h.ed.find.hits().len(), 2);
        // Click into the second line: its live text field shows the match too.
        h.click_end(FieldKey::body(1));
        h.frame(Vec::new());
        assert_eq!(h.f().sel.focus, Focus::Field(FieldKey::body(1)));
        let marked = |h: &H, start: &str| {
            fn find(shape: &egui::Shape, start: &str) -> Option<bool> {
                match shape {
                    egui::Shape::Text(t) if t.galley.text().starts_with(start) => {
                        Some(t.galley.job.sections.iter().any(|s| s.format.background != Color32::TRANSPARENT))
                    }
                    egui::Shape::Vec(v) => v.iter().find_map(|s| find(s, start)),
                    _ => None,
                }
            }
            h.shapes.iter().find_map(|c| find(&c.shape, start)).unwrap_or(false)
        };
        assert!(marked(&h, "and more"), "the line with the caret");
        assert!(marked(&h, "buy"), "another line");
    }

    #[test]
    fn table_columns_are_where_the_divider_row_puts_them() {
        let text = "| left | middle | right |\n| --- | :---: | ---: |\n| wide enough | a | b |\n| wide enough | wide enough | wide enough |\n| short |";
        let mut h = H::new(text);
        // From the left and right edges of a cell to its text.
        fn sides(h: &H, row: usize, col: usize) -> (f32, f32) {
            let f = h.f().field_geo(cell(0, row, col)).unwrap();
            let line = &f.galley.rows[0];
            let left = f.text.x + line.pos.x;
            (left - f.hit.left(), f.hit.right() - left - line.size.x)
        }
        let near = |a: f32, b: f32| (a - b).abs() <= 1.1;
        h.frame(Vec::new());
        let pad = sides(&h, 1, 0).0;
        for live in [false, true] {
            for row in 0..3 {
                if live {
                    h.click_end(cell(0, row, 1));
                    h.click_end(cell(0, row, 2));
                }
                let ((l, r), (_, right)) = (sides(&h, row, 1), sides(&h, row, 2));
                assert!(near(l, r) && near(right, pad), "row {row}: {l} {r}, {right}");
            }
        }
        // A cell a short row leaves out: the caret starts where its text will be.
        let (l, r) = sides(&h, 3, 1);
        assert!(near(l, r));
        // Typing in the middle and on the right, and clicking where it shows.
        h.click_end(cell(0, 1, 2));
        h.typed("cd");
        assert!(h.note.text.contains("| a | bcd |"), "{}", h.note.text);
        assert!(near(sides(&h, 1, 2).1, pad));
        let caret = h.f().spot_rect(Spot::new(cell(0, 1, 2), 3), 0.0).unwrap().center();
        assert!(near(h.f().field_geo(cell(0, 1, 2)).unwrap().hit.right() - caret.x, pad), "the caret is at the end");
        // Spaces typed at the end hang into the padding, never out of the cell.
        for _ in 0..12 {
            h.typed(" ");
            let (_, galley, at) = h.f().galley.clone().unwrap();
            let caret = at.x + galley.pos_from_cursor(CCursor::new(h.sel().range.end)).max.x;
            let right = h.f().origin.x + h.f().field_geo(cell(0, 1, 2)).unwrap().hit.right();
            assert!(caret <= right, "{caret} in a cell that ends at {right}");
        }
        // Turned off, all are on the left and the note stays.
        let before = h.note.text.clone();
        h.settings.editor_align_columns = false;
        h.frame(Vec::new());
        assert!((0..3).all(|col| near(sides(&h, 1, col).0, pad)));
        assert_eq!(h.note.text, before);
    }

    #[test]
    fn text_stays_inside_its_column_in_a_table_too_wide_for_the_page() {
        // 40 columns are narrower than a line's least width; 150 are
        // narrower than a letter.
        for cols in [40, 150] {
            let row = |c: &str| format!("|{}", format!(" {c} |").repeat(cols));
            let text = format!("{}\n{}\n{}\nend", row("Head"), row("---"), row("x x x x"));
            let mut h = H::new(&text);
            h.frame(Vec::new());
            let (f, origin) = (h.f(), h.f().origin);
            let g = &f.geo[0];
            let Deco::Table { cols: xs, rows, .. } = &g.deco else { panic!("a table") };
            let column = |x: f32| xs.iter().rposition(|&left| left <= x - origin.x).expect("in the table");
            for fg in &g.fields {
                let (left, right) = (xs[fg.key.col], xs[fg.key.col + 1]);
                assert!(fg.text.x >= left && fg.text.x + fg.wrap <= right + 0.01, "{cols} columns, column {}: {left}..{right}, wrap {}", fg.key.col, fg.wrap);
                if cols == 40 {
                    let drawn = fg.text.x + fg.galley.rect.max.x;
                    assert!(drawn <= right + 0.01, "column {}: {left}..{right}, text to {drawn}", fg.key.col);
                }
            }
            // What is drawn of a cell stays in it.
            let table_bottom = origin.y + g.top + rows.last().copied().unwrap_or(0.0);
            let mut cells = 0;
            for c in &h.shapes {
                let egui::Shape::Text(t) = &c.shape else { continue };
                if t.pos.y > table_bottom || !matches!(t.galley.text(), "Head" | "x x x x") {
                    continue;
                }
                cells += 1;
                let col = column(t.pos.x);
                assert!(c.clip_rect.right() <= origin.x + xs[col + 1] + 0.01, "{cols} columns, column {col} drawn up to {}", c.clip_rect.right());
            }
            assert!(cells >= 2 * 10, "{cols} columns: {cells} cells drawn");
        }
    }

    #[test]
    fn a_long_header_over_short_rows_measures_only_the_cells_there_are() {
        // About 40 KB of Markdown standing for five million cells.
        let cols = 512;
        let mut text = format!("|{}\n|{}\n", " h |".repeat(cols), " --- |".repeat(cols));
        text.push_str(&"| x |\n".repeat(10_000));
        let mut h = H::new(&text);
        h.frame(Vec::new());
        assert_eq!(h.f().geo[0].fields.len(), cols + 10_000);

        // Cells a row leaves out still take clicks, Tab and typing.
        let mut h = H::new("| a | b | c | d |\n| --- | --- | --- | --- |\n| x |\n\nend");
        h.click_at(h.field_pos(cell(0, 1, 2), vec2(2.0, 5.0)));
        assert_eq!(h.sel().focus, Focus::Field(cell(0, 1, 2)));
        h.typed("y");
        h.key(Modifiers::NONE, Key::Tab);
        h.typed("z");
        assert_eq!(h.note.text, "| a | b | c | d |\n| --- | --- | --- | --- |\n| x |  | y | z |\n\nend");
        // And only the cells there are have a place of their own.
        assert_eq!(h.f().geo[0].fields.len(), 8);
    }

    #[test]
    fn enter_in_code_writes_the_notes_own_line_break() {
        for nl in ["\n", "\r\n"] {
            let mut h = H::new(&format!("```{nl}ab{nl}```{nl}end"));
            h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 1));
            h.frame(Vec::new());
            h.key(Modifiers::NONE, Key::Enter);
            h.typed("c");
            assert_eq!(h.note.text, format!("```{nl}a{nl}cb{nl}```{nl}end"), "{nl:?}");
            // Shift+Enter still leaves the code.
            h.key(Modifiers::SHIFT, Key::Enter);
            assert_eq!(h.sel().focus, Focus::Field(FieldKey::body(1)), "{nl:?}");
        }
    }

    /// A note open with the caret after `before`, which is in its first code
    /// block.
    fn in_code(note: &str, before: &str) -> H {
        let mut h = H::new(note);
        let block = h.f().doc.blocks.iter().position(|b| matches!(b.kind, Kind::Code(_))).expect("a code block");
        let code = h.f().doc.field_source(FieldKey::body(block)).into_owned();
        let at = code.find(before).expect("in the code") + before.len();
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(block), code[..at].chars().count()));
        h.frame(Vec::new());
        h
    }

    fn code_deco(h: &H, block: usize) -> &CodeDeco {
        let Deco::Code(c) = &h.f().geo[block].deco else { panic!("block {block} is no code block") };
        c
    }

    #[test]
    fn code_is_typed_with_its_indentation_and_left_after_two_blank_lines() {
        for nl in ["\n", "\r\n"] {
            let mut h = in_code(&["a", "```python", "x = 1", "```", "b"].join(nl), "x = 1");
            h.key(Modifiers::NONE, Key::Enter);
            h.typed("if x:");
            h.key(Modifiers::NONE, Key::Enter);
            h.typed("y(");
            h.key(Modifiers::NONE, Key::Tab);
            h.typed("z");
            h.key(Modifiers::NONE, Key::Enter);
            // Backspace takes a whole level back.
            h.key(Modifiers::NONE, Key::Backspace);
            h.typed("done()");
            assert_eq!(h.note.text, ["a", "```python", "x = 1", "if x:", "    y(    z", "done()", "```", "b"].join(nl));
            h.key(Modifiers::NONE, Key::Enter);
            h.key(Modifiers::NONE, Key::Enter);
            assert_eq!(h.sel().focus, Focus::Field(FieldKey::body(1)));
            h.key(Modifiers::NONE, Key::Enter);
            h.typed("after");
            assert_eq!(h.note.text, ["a", "```python", "x = 1", "if x:", "    y(    z", "done()", "```", "after", "b"].join(nl));
            // Leaving is one step back, and the blank lines are there again.
            h.key(Modifiers::COMMAND, Key::Z);
            h.key(Modifiers::COMMAND, Key::Z);
            assert!(h.note.text.ends_with(&["done()", "", "", "```", "b"].join(nl)), "{:?}", h.note.text);
        }
    }

    #[test]
    fn quoted_code_is_indented_inside_its_quote_and_has_no_line_numbers() {
        let mut h = H::new("> ```js\n> a\n> b\n> ```\nend");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 10..15));
        h.frame(Vec::new());
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "> ```js\n>   a\n>   b\n> ```\nend");
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.note.text, "> ```js\n> a\n> b\n> ```\nend");
        // Nothing to indent on a fence.
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 2));
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "> ```js\n> a\n> b\n> ```\nend");
        // It is shown as its source, which has no room for numbers.
        h.settings.code_blocks.line_numbers = true;
        h.frame(Vec::new());
        h.frame(Vec::new());
        let texts = |h: &H| {
            fn count(shape: &egui::Shape) -> usize {
                match shape {
                    egui::Shape::Text(t) => usize::from(t.galley.text().trim().parse::<u32>().is_ok()),
                    egui::Shape::Vec(v) => v.iter().map(count).sum(),
                    _ => 0,
                }
            }
            h.shapes.iter().map(|c| count(&c.shape)).sum::<usize>()
        };
        assert_eq!(texts(&h), 0);
        let mut h = H::new("```js\na\nb\n```\nend");
        h.settings.code_blocks.line_numbers = true;
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(texts(&h), 2);
    }

    #[test]
    fn enter_in_quoted_code_stays_in_the_quote() {
        let mut h = H::new("> ```py\n> if x:\n> ```\nend");
        assert!(matches!(h.f().doc.blocks[0].kind, Kind::Raw));
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), "> ```py\n> if".len()));
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Enter);
        h.typed("y");
        assert_eq!(h.note.text, "> ```py\n> if\n> y x:\n> ```\nend");
        // After its last fence the next line is one of the quote.
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), h.note.text.len() - 4));
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Enter);
        h.typed("z");
        assert_eq!(h.note.text, "> ```py\n> if\n> y x:\n> ```\n> z\nend");
    }

    #[test]
    fn typing_in_long_code_keeps_few_of_its_old_layouts() {
        let mut h = in_code(&format!("```rust\n{}\n```", "let a = 1;\n".repeat(4000)), "let a");
        for _ in 0..20 {
            h.typed("b");
        }
        assert!(h.f().layouts.map.len() <= 6, "{}", h.f().layouts.map.len());
        // Of a short block all of them, up to a point.
        let mut h = in_code("```rust\nlet a = 1;\n```", "let a");
        for _ in 0..20 {
            h.typed("b");
        }
        assert!(h.f().layouts.map.len() > 15);
    }

    #[test]
    fn tab_indents_the_lines_of_code_selected() {
        let mut h = in_code("```js\na\nb\nc\n```", "a\nb");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 0..3));
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "```js\n  a\n  b\nc\n```");
        h.key(Modifiers::SHIFT, Key::Tab);
        assert_eq!(h.note.text, "```js\na\nb\nc\n```");
        // Settings can say what a level is.
        h.settings.code_blocks.indent = "tab".into();
        h.key(Modifiers::NONE, Key::Tab);
        assert_eq!(h.note.text, "```js\n\ta\n\tb\nc\n```");
    }

    #[test]
    fn selected_lines_become_a_code_block_in_the_notes_language() {
        let mut h = H::new("```py\nx\n```\none\n\n- two\nthree");
        let lines = h.f().spanned(Spot::new(FieldKey::body(1), 1), Spot::new(FieldKey::body(3), 2));
        h.ed.rich.set_sel(lines);
        h.frame(Vec::new());
        h.ed.pending = Some(Action::Tool(Tool::CodeBlock));
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(h.note.text, "```py\nx\n```\n```py\none\n\n- two\n```\nthree");
        assert_eq!(h.sel(), Sel::field(FieldKey::body(1), 0..10));
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "```py\nx\n```\none\n\n- two\nthree");
    }

    #[test]
    fn a_blocks_language_is_picked_from_a_list_and_its_code_copied() {
        let mut h = in_code("a\n```python x\r\ndef\r\nlet\r\n```\nb", "def");
        let bar = |h: &H, x: f32| {
            let c = code_deco(h, 1).frame.all;
            h.f().origin + vec2(if x < 0.0 { c.right() + x } else { c.left() + x }, h.f().geo[1].top + c.top() + 12.0)
        };
        let plain = h.colors_of("def");
        let at = bar(&h, 30.0);
        h.click_at(at);
        assert!(h.f().languages.is_some());
        // Typing finds a language and doesn't reach the code.
        h.typed("rust");
        h.key(Modifiers::NONE, Key::Enter);
        assert!(h.f().languages.is_none());
        assert_eq!(h.note.text, "a\n```rust x\r\ndef\r\nlet\r\n```\nb");
        assert_ne!(h.colors_of("def"), plain, "a keyword of Python, a name in Rust");
        // The caret is still in the code.
        h.typed("!");
        assert_eq!(h.note.text, "a\n```rust x\r\ndef!\r\nlet\r\n```\nb");
        h.key(Modifiers::COMMAND, Key::Z);
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "a\n```python x\r\ndef\r\nlet\r\n```\nb");
        // Escape and the button itself close the list.
        for close in [true, false] {
            h.click_at(at);
            assert!(h.f().languages.is_some());
            if close { h.key(Modifiers::NONE, Key::Escape) } else { h.click_at(at) }
            assert!(h.f().languages.is_none(), "{close}");
        }
        let caret = h.sel();
        let copy = bar(&h, -14.0);
        h.click_at(copy);
        assert_eq!(h.sel(), caret);
        assert_eq!(h.copied.as_deref(), Some("def\nlet"));
        assert_eq!(h.note.text, "a\n```python x\r\ndef\r\nlet\r\n```\nb");
    }

    #[test]
    fn code_in_a_list_is_copied_without_the_items_indentation() {
        let mut h = in_code("- a\n  ```js\n  if (b) {\n    c\n  }\n  ```\n- d", "c");
        // Enter and Tab keep to it.
        h.key(Modifiers::NONE, Key::Enter);
        h.key(Modifiers::NONE, Key::Tab);
        h.typed("d");
        assert_eq!(h.note.text, "- a\n  ```js\n  if (b) {\n    c\n      d\n  }\n  ```\n- d");
        let i = h.f().doc.blocks.iter().position(|b| matches!(b.kind, Kind::Code(_))).expect("the code");
        let c = code_deco(&h, i).frame.all;
        let copy = h.f().origin + vec2(c.right() - 14.0, h.f().geo[i].top + c.top() + 12.0);
        h.click_at(copy);
        assert_eq!(h.copied.as_deref(), Some("if (b) {\n  c\n    d\n}"));
    }

    #[test]
    fn long_lines_of_code_scroll_with_the_caret_or_wrap() {
        let long = "word ".repeat(80);
        let mut h = in_code(&format!("```\nshort\n{long}\n```\nb"), "short\n");
        assert!(code_deco(&h, 0).room > 0.0);
        assert_eq!(h.f().code_x, [0.0]);
        h.key(Modifiers::NONE, Key::End);
        let far = h.f().code_x[0];
        assert!(far > 100.0 && far <= code_deco(&h, 0).room);
        // The caret is in view, and the block no wider than the page.
        let view = code_deco(&h, 0).frame.view;
        let caret = h.f().geo[0].fields[0].galley.pos_from_cursor(CCursor::new(h.sel().range.end)).left();
        assert!((0.0..=view.width()).contains(&(caret - far)), "{caret} {far} {view:?}");
        h.key(Modifiers::NONE, Key::Home);
        assert_eq!(h.f().code_x, [0.0]);
        // Shorter code can't stay scrolled away.
        h.key(Modifiers::NONE, Key::End);
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 0..6 + long.len()));
        h.typed("x");
        assert_eq!(h.f().code_x, [0.0]);
        h.key(Modifiers::COMMAND, Key::Z);
        let height = code_deco(&h, 0).frame.all.height();
        h.settings.code_blocks.wrap = true;
        h.frame(Vec::new());
        assert_eq!(code_deco(&h, 0).room, 0.0);
        assert!(code_deco(&h, 0).frame.all.height() > height);
    }

    #[test]
    fn typing_in_code_lays_it_out_once_for_each_key() {
        let mut h = in_code("```rust\nfn a() {}\n```", "fn a");
        h.typed("b");
        let one = Arc::clone(&h.f().geo[0].fields[0].galley);
        assert_eq!(one.text(), "fn ab() {}");
        h.frame(vec![Event::Text("c".into())]);
        let typed = h.f().galley.as_ref().map(|(_, g, _)| Arc::clone(g)).unwrap();
        h.frame(Vec::new());
        // What the live field was drawn with is what the note is drawn with.
        assert!(Arc::ptr_eq(&typed, &h.f().geo[0].fields[0].galley));
        assert_eq!(typed.text(), "fn abc() {}");
    }

    /// Whatever adds lines to a Windows note adds them as Windows lines.
    #[test]
    fn lines_added_to_a_windows_note_end_as_its_own_do() {
        let paste = |s: &str| Event::Paste(s.into());
        let adds: [(&str, Vec<Event>, Option<Tool>); 8] = [
            ("table", Vec::new(), Some(Tool::Table)),
            ("code block", Vec::new(), Some(Tool::CodeBlock)),
            ("divider", Vec::new(), Some(Tool::Divider)),
            ("Enter", vec![press(Key::Enter, Modifiers::NONE)], None),
            ("Shift+Enter", vec![press(Key::Enter, Modifiers::SHIFT)], None),
            ("paste", vec![paste("1\n2\n")], None),
            ("Windows paste", vec![paste("1\r\n\r\n2")], None),
            ("dictation", vec![Event::Text("1\n2".into())], None),
        ];
        let unix = "# T\n\n- ab\n\n```\ncode\n```\n\nend";
        for (what, events, tool) in adds {
            let modifiers = if what == "Shift+Enter" { Modifiers::SHIFT } else { Modifiers::NONE };
            for block in 0..rich::Doc::parse(unix).blocks.len() {
                let [a, b] = [unix.to_owned(), unix.replace('\n', "\r\n")].map(|text| {
                    let mut h = H::new(&text);
                    h.ed.rich.set_sel(Sel::caret(FieldKey::body(block), 0));
                    h.frame(Vec::new());
                    if let Some(tool) = tool {
                        h.ed.pending = Some(Action::Tool(tool));
                    }
                    h.frame_with(events.clone(), modifiers);
                    h.frame(Vec::new());
                    h.typed("x");
                    h.note.text
                });
                assert!(a.contains('x') && !a.contains('\r'), "{what} in block {block}: {a:?}");
                assert_eq!(b, a.replace('\n', "\r\n"), "{what} in block {block}");
            }
        }
    }

    #[test]
    fn windows_line_endings_in_code_stay_whole() {
        let note = |code: &str| format!("```\r\n{code}\r\n```\r\nend");
        let open = |at: usize| {
            let mut h = H::new(&note("ab\r\ncd"));
            h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), at));
            h.frame(Vec::new());
            h
        };
        // End, then typing, in one frame and in two.
        let mut h = open(0);
        h.frame(vec![press(Key::End, Modifiers::NONE), Event::Text("x".into())]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, note("abx\r\ncd"));
        h.key(Modifiers::NONE, Key::End);
        assert_eq!(h.sel().range, 3..3);
        h.typed("y");
        assert_eq!(h.note.text, note("abxy\r\ncd"));
        // A click past the line's end, then Enter.
        let mut h = open(0);
        h.click_at(h.field_pos(FieldKey::body(0), vec2(200.0, 5.0)));
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, note("ab\r\n\r\ncd"));
        // The same click while the caret is elsewhere in the note.
        let mut h = open(0);
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(1), 0));
        h.frame(Vec::new());
        h.click_at(h.field_pos(FieldKey::body(0), vec2(200.0, 5.0)));
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(0), 2));
        // Arrows cross the line ending in one press, and Backspace and
        // Delete take all of it.
        h.key(Modifiers::NONE, Key::ArrowRight);
        assert_eq!(h.sel().range, 4..4);
        h.key(Modifiers::NONE, Key::ArrowLeft);
        assert_eq!(h.sel().range, 2..2);
        h.key(Modifiers::NONE, Key::Delete);
        assert_eq!(h.note.text, note("abcd"));
        let mut h = open(4);
        h.key(Modifiers::NONE, Key::Backspace);
        assert_eq!(h.note.text, note("abcd"));
        // Typing, a move the text field makes itself and more typing in one
        // frame; and a held arrow, which doesn't queue up.
        let mut h = open(2);
        h.frame_with(vec![Event::Text("x".into()), press(Key::ArrowRight, Modifiers::SHIFT)], Modifiers::SHIFT);
        h.frame(Vec::new());
        assert_eq!((h.note.text.clone(), h.sel().range), (note("abx\r\ncd"), 3..5));
        let mut h = open(1);
        h.frame_with(vec![press(Key::ArrowRight, Modifiers::SHIFT); 3], Modifiers::SHIFT);
        assert_eq!((h.sel().range, h.f().queued()), (1..5, false));
    }

    #[test]
    fn the_link_editor_keeps_a_picture_a_picture() {
        let mut h = H::new("See ![diagram](cell.png) here");
        let apply = |h: &mut H, target: Option<&str>| {
            h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 6));
            h.frame(Vec::new());
            h.ed.rich.open_link_editor();
            if let (Some(t), Some(edit)) = (target, h.ed.rich.link.as_mut()) {
                t.clone_into(&mut edit.target);
            }
            h.frame(Vec::new());
            h.key(Modifiers::NONE, Key::Enter);
            assert!(h.f().link.is_none(), "applied");
        };
        apply(&mut h, None);
        assert_eq!(h.note.text, "See ![diagram](cell.png) here");
        // A new place with a space in it stays one destination.
        apply(&mut h, Some("my cell.png"));
        assert_eq!(h.note.text, "See ![diagram](<my cell.png>) here");
        apply(&mut h, Some("cell.png \"The cell\""));
        assert_eq!(h.note.text, "See ![diagram](cell.png \"The cell\") here");
        // A parenthesis left open is escaped, and the file is still found.
        apply(&mut h, Some("cell( draft.png"));
        assert_eq!(h.note.text, "See ![diagram](<cell\\( draft.png>) here");
        let dest = links::parse_destination("<cell\\( draft.png>").map(|d| d.target);
        assert_eq!(dest, Some(links::Target::Relative("cell( draft.png".into())));
        apply(&mut h, Some("a)b.png"));
        assert_eq!(h.note.text, "See ![diagram](a\\)b.png) here");
        // What can't be a picture link leaves the picture, and the form
        // stays: one ending in a lone backslash, or an address the picture
        // couldn't be found by (`<` never closed).
        for bad in ["a\\", "<cell.png"] {
            let before = h.note.text.clone();
            h.ed.rich.link = None;
            h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 6));
            h.frame(Vec::new());
            h.ed.rich.open_link_editor();
            h.ed.rich.link.as_mut().expect("open").target = bad.into();
            h.frame(Vec::new());
            h.key(Modifiers::NONE, Key::Enter);
            assert_eq!(h.note.text, before, "{bad}");
            assert!(h.f().link.as_ref().is_some_and(|e| e.refused && e.target == bad), "the form stays open: {bad}");
        }
        // An address in angle brackets is applied as written.
        h.ed.rich.link = None;
        apply(&mut h, Some("<my cell.png>"));
        assert_eq!(h.note.text, "See ![diagram](<my cell.png>) here");
        // Other links are still worked out from what is typed.
        let mut h = H::new("See notes here");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 4..9));
        h.frame(Vec::new());
        h.ed.rich.open_link_editor();
        h.ed.rich.link.as_mut().expect("open").target = "Week 2".into();
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "See [[Week 2|notes]] here");
    }

    #[test]
    fn the_link_editor_keeps_the_form_when_the_new_address_cant_be_written() {
        let mut h = H::new("See [x](https://old.test) here");
        let apply = |h: &mut H, target: &str| {
            h.ed.rich.link = None;
            h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 4));
            h.frame(Vec::new());
            h.ed.rich.open_link_editor();
            target.clone_into(&mut h.ed.rich.link.as_mut().expect("open").target);
            h.frame(Vec::new());
            h.key(Modifiers::NONE, Key::Enter);
        };
        // A lone backslash at the end would escape the closing parenthesis:
        // the old address stays, and so does the form, saying so.
        apply(&mut h, "https://new.test/\\");
        assert_eq!(h.note.text, "See [x](https://old.test) here");
        assert!(h.f().link.as_ref().is_some_and(|e| e.refused), "the form stays open");
        apply(&mut h, "https://new.test/");
        assert_eq!(h.note.text, "See [x](https://new.test/) here");
        assert!(h.f().link.is_none(), "applied");
        // A long picture description with a long new address is checked
        // once, not once per character.
        let label = "d".repeat(20_000);
        let mut h = H::new(&format!("See ![{label}](cell.png) here"));
        let target = format!("<{}.png>", "p".repeat(20_000));
        let started = std::time::Instant::now();
        h.ed.rich.set_sel(Sel::caret(FieldKey::body(0), 5));
        h.frame(Vec::new());
        h.ed.rich.open_link_editor();
        target.clone_into(&mut h.ed.rich.link.as_mut().expect("open").target);
        h.frame(Vec::new());
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, format!("See ![{label}]({target}) here"));
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "took {:?}", started.elapsed());
    }

    #[test]
    fn typing_queued_when_the_mode_switches_is_written_first() {
        let typing = || vec![Event::Text("A".into()), press(Key::Enter, Modifiers::NONE), Event::Text("B".into())];
        // Formatted to source.
        let mut h = H::new("x");
        h.frame(typing());
        assert!(h.ed.rich.queued(), "Enter and what follows wait a frame");
        h.settings.editor_markdown = true;
        for _ in 0..3 {
            h.frame(Vec::new());
        }
        assert_eq!((h.note.text.as_str(), h.ed.formatted_mode), ("xA\nB", Some(false)));
        // Source to formatted.
        h.frame(vec![Event::Text("C".into()), press(Key::Enter, Modifiers::NONE), Event::Text("D".into())]);
        assert!(!h.ed.deferred_input.is_empty(), "Enter and what follows wait a frame");
        h.settings.editor_markdown = false;
        for _ in 0..3 {
            h.frame(Vec::new());
        }
        assert_eq!((h.note.text.as_str(), h.ed.formatted_mode), ("xA\nBC\nD", Some(true)));
    }

    #[test]
    fn a_box_ticked_in_reading_view_is_a_step_formatted_undo_takes_back() {
        let mut h = H::new("- [ ] buy milk\nend");
        super::super::toggle_mode(&mut h.ed);
        h.frame(Vec::new());
        h.frame(Vec::new());
        let label = h
            .shapes
            .iter()
            .find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.text().starts_with("buy milk") => Some(t.pos + vec2(0.0, t.galley.size().y / 2.0)),
                _ => None,
            })
            .expect("reading view shows the item");
        // The box is just before its text.
        h.click_at(label - vec2(14.0, 0.0));
        assert_eq!(h.note.text, "- [x] buy milk\nend");
        super::super::toggle_mode(&mut h.ed);
        h.frame(Vec::new());
        h.frame(Vec::new());
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "- [ ] buy milk\nend");
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        assert_eq!(h.note.text, "- [x] buy milk\nend");
    }

    #[test]
    fn pictures_placed_a_frame_apart_leave_the_caret_typing() {
        // Each picture takes the caret to a line of its own; the second
        // lands before the editor has seen focus follow it to the first.
        let mut h = H::new("Mitosis");
        for name in ["a.png", "b.png"] {
            h.ed.inserts.push((format!("![{name}]({name})"), None));
            h.frame(Vec::new());
        }
        h.typed("x");
        assert_eq!(h.note.text.matches('x').count(), 1, "typing goes on: {:?}", h.note.text);
        h.key(Modifiers::COMMAND, Key::Z);
        h.key(Modifiers::COMMAND, Key::Z);
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "Mitosis");
    }

    #[test]
    fn a_web_address_pasted_over_text_links_it_even_with_parentheses() {
        let mut h = H::new("the syllabus");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 4..12));
        h.frame(vec![Event::Paste("https://example.com/a(b".into())]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "the [syllabus](https://example.com/a%28b)");
    }

    #[test]
    fn a_real_class_note_round_trips_through_formatted_editing() {
        let mut h = H::new(NOTE);
        // Edit the existing Nucleus cell and the first paragraph.
        h.click_end(cell(4, 1, 1));
        h.typed(" and RNA");
        h.click_end(FieldKey::body(2));
        h.typed(" Then quiz.");
        let saved = h.note.text.clone();
        assert_eq!(
            saved,
            "# Cell biology\n\nSee [[Week 2|last week]] first. Then quiz.\n\n| Organelle | Job |\n| --- | --- |\n| Nucleus | DNA and RNA |\n| Ribosome |  |\n\n![A cell](cell.png)\n"
        );
        // Reopened, it reads the same: the wiki link, table and picture are intact.
        let doc = Doc::parse(&saved);
        assert!(matches!(doc.blocks[6].kind, Kind::Image));
        let line = doc.rich(FieldKey::body(2));
        assert_eq!(line.content.text, "See last week first. Then quiz.");
        assert!(line.content.attr[4].link.as_deref() == Some(&Link::Wiki(Some("Week 2".into()))));
    }

    /// The press and the release each find the page where the last frame drew
    /// it, however far it has moved by the frame that takes them.
    #[test]
    fn a_click_on_a_moving_page_goes_where_it_was_seen() {
        let table = "| Organelle | Job |\n| --- | --- |\n| Nucleus | DNA |\n| Ribosome | RNA |\n";
        let text = format!("{}{table}{}", "above\n\n".repeat(20), "\nbelow\n".repeat(40));
        let wheel = |y| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, y),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        };
        let key = cell(40, 1, 1);
        let mut moved = 0;
        // A wheel's glide up and down, and jumps on their way there.
        for (by, jump) in [(120.0, None), (-120.0, None), (0.0, Some(0)), (0.0, Some(text.len()))] {
            for frames in 1..8 {
                let mut h = H::new(&text);
                let at = text.find("DNA").unwrap();
                jump_to(&mut h.ed, at);
                (0..60).for_each(|_| h.frame(Vec::new()));
                let pos = h.field_pos(key, Vec2::ZERO);
                match jump {
                    Some(to) => {
                        jump_to(&mut h.ed, to);
                        h.frame(Vec::new());
                    }
                    None => h.frame(vec![Event::PointerMoved(pos), wheel(by)]),
                }
                (1..frames).for_each(|_| h.frame(Vec::new()));
                if !(20.0..560.0).contains(&h.field_pos(key, Vec2::ZERO).y) {
                    continue;
                }
                let before = h.f().origin.y;
                h.click_end(key);
                moved += usize::from((h.f().origin.y - before).abs() > 8.0);
                assert_eq!(h.sel(), Sel::caret(key, 3), "{by} {jump:?}, after {frames} frames");
            }
        }
        assert!(moved > 4, "the page moved under {moved} clicks");
    }

    #[test]
    fn a_picture_that_loads_as_the_mouse_is_pressed_moves_nothing_yet() {
        let root = folder_with_picture("press");
        let mut h = H::new("one");
        h.root.clone_from(&root);
        h.note.text = "one\n![cell](cell.png)\nthree\nfour\nfive\nsix".into();
        h.frame(Vec::new());
        // Its size is known by now, and the next frame would take it.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let key = FieldKey::body(2);
        h.click_end(key);
        assert_eq!(h.sel(), Sel::caret(key, 5));
        h.until("the picture", |h| !pictures(&h.shapes).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn switching_modes_mid_composition_drops_the_provisional_text() {
        let mut h = H::new("abc");
        // An input method's unfinished text, when Settings switches modes.
        h.ed.rich.buf.push('か');
        h.ed.composing = true;
        h.settings.editor_markdown = true;
        h.frame(Vec::new());
        h.ed.composing = false;
        // Source editing doesn't wait for the formatted editor.
        super::super::toggle_mode(&mut h.ed);
        h.frame(Vec::new());
        assert!(h.ed.reading, "reading view opens");
        super::super::toggle_mode(&mut h.ed);
        h.settings.editor_markdown = false;
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(!h.ed.reading);
        assert_eq!(h.note.text, "abc", "the provisional text is never written");
    }

    #[test]
    fn pasting_onto_a_picture_uses_the_notes_line_breaks() {
        let mut h = H::new("![x](a.png)\r\nend");
        h.ed.rich.set_sel(Sel::block(0));
        h.ed.rich.want_focus = true;
        h.frame(Vec::new());
        h.frame(vec![Event::Paste("one\ntwo".into())]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "![x](a.png)\r\none\r\ntwo\r\nend");
    }

    #[test]
    fn typing_between_two_commands_in_one_frame_is_kept() {
        let enter = || press(Key::Enter, Modifiers::NONE);
        let mut h = H::new("- milk");
        h.frame(vec![enter(), Event::Text("eggs".into()), enter(), Event::Text("tea".into())]);
        for _ in 0..4 {
            h.frame(Vec::new());
        }
        assert_eq!(h.note.text, "- milk\n- eggs\n- tea");
    }

    #[test]
    fn typing_brackets_suggests_notes_and_writes_the_link() {
        let mut h = H::new("");
        let root = h.with_notes("pick", &[("Math/Vectors.md", "# Vectors\n## Dot product\n"), ("Biology/Week 2.md", "")]);
        h.typed("See [[vec");
        assert_eq!(h.ed.links.start(), Some(6), "the list follows the name typed after [[");
        h.key(Modifiers::NONE, Key::Enter);
        assert_eq!(h.note.text, "See [[Vectors]]");
        assert_eq!(h.sel(), Sel::caret(FieldKey::body(0), 11));
        assert!(h.ed.links.start().is_none());
        // Typing on after the link doesn't extend it.
        h.typed(" first");
        assert_eq!(h.note.text, "See [[Vectors]] first");
        // A heading of a note, then a missing note to create.
        h.typed(", [[Vectors#dot");
        h.key(Modifiers::NONE, Key::Tab);
        assert!(h.note.text.ends_with(", [[Vectors#Dot product]]"), "{}", h.note.text);
        h.typed(" and [[Optics");
        h.key(Modifiers::NONE, Key::Enter);
        assert!(h.note.text.ends_with(" and [[Optics]]"), "{}", h.note.text);
        assert_eq!(h.created.as_deref(), Some("Optics"));
        // Escape closes the list and keeps the caret in the note.
        h.typed(" [[we");
        assert!(h.ed.links.start().is_some());
        h.key(Modifiers::NONE, Key::Escape);
        assert!(h.ed.links.start().is_none() && h.ed.focused);
        // The unfinished brackets stay text (an open `[[` needs no escaping).
        assert!(h.note.text.ends_with("[[Optics]] [[we"), "{}", h.note.text);
        assert!(h.f().doc.rich(FieldKey::body(0)).content.text.ends_with("Optics [[we"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_suggestion_is_chosen_with_what_was_typed_before_the_key() {
        let mut h = H::new("");
        let root = h.with_notes("pick-order", &[("Math/Vectors.md", ""), ("Math/Vexed.md", "")]);
        h.typed("See [[ve");
        assert!(h.ed.links.start().is_some());
        // A letter and Enter in the same frame: the letter reaches the
        // query first, so Enter picks the note the whole name asks for.
        h.frame(vec![Event::Text("x".into()), press(Key::Enter, Modifiers::NONE)]);
        for _ in 0..3 {
            h.frame(Vec::new());
        }
        assert_eq!(h.note.text, "See [[Vexed]]");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn escape_closes_suggestions_only_for_the_line_it_was_pressed_in() {
        let mut h = H::new("\n[[ma");
        let root = h.with_notes("escape-scope", &[("Math/Vectors.md", "")]);
        h.click_end(FieldKey::body(0));
        h.typed("[[ve");
        assert!(h.ed.links.start().is_some());
        h.key(Modifiers::NONE, Key::Escape);
        assert!(h.ed.links.start().is_none());
        // Another line, the caret at the same place in it.
        h.click_end(FieldKey::body(1));
        h.typed("t");
        assert_eq!(h.ed.links.start(), Some(2), "typing after [[ in another line suggests again");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_wiki_link_typed_in_full_becomes_a_link_and_undo_keeps_the_brackets() {
        let mut h = H::new("Read ");
        h.typed("[[Week 2|last week]]");
        assert_eq!(h.note.text, "Read [[Week 2|last week]]");
        assert_eq!(h.f().doc.rich(FieldKey::body(0)).content.text, "Read last week");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.f().doc.rich(FieldKey::body(0)).content.text, "Read [[Week 2|last week]]", "the characters as typed");
        assert_ne!(h.note.text, "Read [[Week 2|last week]]");
        // In a table cell too, and the cell's pipe is escaped.
        let mut h = H::new("| a |\n| --- |\n| x |");
        h.click_end(cell(0, 1, 0));
        h.typed(" [[Cells]]");
        assert_eq!(h.note.text, "| a |\n| --- |\n| x [[Cells]] |");
    }

    #[test]
    fn links_to_missing_notes_are_red_and_paper_rules_follow_the_lines() {
        let mut h = H::new("Fine [[Vectors]] and broken [[Nowhere]]\n\nlast");
        let root = h.with_notes("broken", &[("Math/Vectors.md", "")]);
        h.click_end(FieldKey::body(2));
        h.frame(Vec::new());
        let red = Style::from_ui(&egui::Ui::new(h.ctx.clone(), Id::new("t"), UiBuilder::new()), h.settings.editor_font_size, &h.settings).broken;
        let colors = h.colors_of("Fine Vectors");
        assert_eq!(colors.iter().filter(|c| **c == red).count(), 1, "only the missing note's link: {colors:?}");
        assert_eq!(h.rules(), 0);
        h.settings.editor_notebook_paper = true;
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(h.rules() > 3, "a rule under each line and on down the page");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn columns_fit_their_text_and_the_page() {
        assert_eq!(column_widths(&[50.0, 50.0], 300.0, 30.0), vec![150.0, 150.0]);
        let w = column_widths(&[40.0, 900.0], 400.0, 30.0);
        assert_eq!(w[0], 40.0);
        assert!((w.iter().sum::<f32>() - 400.0).abs() < 0.01);
    }

    /// Run a toolbar command, as a click on the note bar does.
    fn run(h: &mut H, action: Action) {
        h.ed.pending = Some(action);
        h.frame(Vec::new());
    }

    #[test]
    fn toolbar_commands_act_on_what_the_reader_sees() {
        let mut h = H::new("Shopping");
        run(&mut h, Action::Heading(2));
        assert_eq!(h.note.text, "## Shopping");
        run(&mut h, Action::Heading(0));
        assert_eq!(h.note.text, "Shopping");
        // A change of case keeps the word's styles and the selection.
        let mut h = H::new("say **hello** there");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 4..9));
        run(&mut h, Action::Case(Case::Upper));
        assert_eq!(h.note.text, "say **HELLO** there");
        assert_eq!(h.f().sel.range, 4..9);
        run(&mut h, Action::Case(Case::Title));
        assert_eq!(h.note.text, "say **Hello** there");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "say **HELLO** there");
        // A character the source writes as an escape is rewritten instead.
        let mut h = H::new(r"a \*b");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(0), 0..4));
        run(&mut h, Action::Case(Case::Upper));
        assert_eq!(h.note.text, r"A \*B");
        // The time is typed at the caret.
        let mut h = H::new("At ");
        run(&mut h, Action::Tool(Tool::Time));
        assert!(h.note.text.len() > 3 && (h.note.text.ends_with("AM") || h.note.text.ends_with("PM")), "{}", h.note.text);
    }

    #[test]
    fn sorting_orders_items_by_their_text_and_keeps_their_checkboxes() {
        let mut h = H::new("# Fruit\n- [ ] pear\n- [x] apple\n- [ ] Banana\n\nnot sorted");
        h.ed.rich.set_sel(Sel::field(FieldKey::body(1), 2..2));
        run(&mut h, Action::Tool(Tool::Sort));
        assert_eq!(h.note.text, "# Fruit\n- [x] apple\n- [ ] Banana\n- [ ] pear\n\nnot sorted");
        // The caret stays in "pear", now the last item.
        assert_eq!(h.f().sel.focus, Focus::Field(FieldKey::body(3)));
        assert_eq!(h.f().sel.range, 2..2);
        // Sorted lines are sorted the other way round.
        run(&mut h, Action::Tool(Tool::Sort));
        assert_eq!(h.note.text, "# Fruit\n- [ ] pear\n- [ ] Banana\n- [x] apple\n\nnot sorted");
        // A numbered list keeps its numbers in place.
        let mut h = H::new("1. pear\r\n2. apple\r\n3. fig");
        run(&mut h, Action::Tool(Tool::Sort));
        assert_eq!(h.note.text, "1. apple\r\n2. fig\r\n3. pear");
        // A lone line has nothing to sort with.
        let mut h = H::new("b\n\na");
        run(&mut h, Action::Tool(Tool::Sort));
        assert_eq!(h.note.text, "b\n\na");
    }

    /// Pictures painted last frame (textured shapes other than text).
    fn pictures(shapes: &[egui::epaint::ClippedShape]) -> Vec<Rect> {
        fn find(shape: &egui::epaint::Shape, out: &mut Vec<Rect>) {
            match shape {
                egui::epaint::Shape::Mesh(m) if m.texture_id != egui::TextureId::default() => out.push(m.calc_bounds()),
                egui::epaint::Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| b.fill_texture_id != egui::TextureId::default()) => out.push(r.rect),
                egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|s| find(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        shapes.iter().for_each(|c| find(&c.shape, &mut out));
        out
    }

    /// A notes folder with a 120×80 picture beside the test note.
    fn folder_with_picture(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("magnetite-formatted-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Biology")).unwrap();
        image::RgbaImage::from_pixel(120, 80, image::Rgba([40, 120, 200, 255])).save(root.join("Biology/cell.png")).unwrap();
        root
    }

    impl H {
        /// Frames until `done`, for pictures loading off the UI thread.
        fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
            for _ in 0..500 {
                if done(self) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
                self.frame(Vec::new());
            }
            panic!("timed out waiting for {what}");
        }
    }

    /// A picture whose file finishes loading between two frames is drawn
    /// at its own size in the first frame that shows it, not stretched into
    /// the box that held its place while it loaded.
    #[test]
    fn a_picture_is_drawn_at_its_own_size_from_the_first_frame() {
        let root = folder_with_picture("picture");
        let mut h = H::new("Notes");
        h.root.clone_from(&root);
        // The picture's link appears; its file starts loading.
        h.note.text = "Notes\n\n![cell](cell.png)".into();
        h.frame(Vec::new());
        h.until("the picture", |h| !pictures(&h.shapes).is_empty());
        let _ = std::fs::remove_dir_all(&root);
        let shown = pictures(&h.shapes)[0];
        assert!((shown.width() - 120.0).abs() < 1.0 && (shown.height() - 80.0).abs() < 1.0, "{shown:?}");
    }

    /// Pictures follow Settings, as in the source editor and reading view:
    /// under the line whose text holds them, or as links.
    #[test]
    fn pictures_go_under_their_line_or_show_as_links() {
        let root = folder_with_picture("picture-display");
        let mut h = H::new("- see ![a cell](cell.png) here\n\n![cell](cell.png)");
        h.root.clone_from(&root);
        h.frame(Vec::new());
        h.until("both pictures", |h| pictures(&h.shapes).len() == 2);
        // The line's text is drawn, and its picture below it, lined up with it.
        let line = &h.f().geo[0];
        assert_eq!(h.f().doc.rich(FieldKey::body(0)).content.text, "see a cell here");
        let (text, tile) = (&line.fields[0], &line.tiles[0]);
        assert!(tile.label.is_none() && tile.rect.top() >= text.text.y + text.galley.size().y);
        assert!((tile.rect.left() - text.text.x).abs() < 0.5 && line.height >= tile.rect.bottom());
        // Shown as links, the line keeps just its text; a line of pictures
        // becomes their labels.
        h.settings.image_display = ImageDisplay::Link;
        h.frame(Vec::new());
        h.frame(Vec::new());
        let _ = std::fs::remove_dir_all(&root);
        assert!(pictures(&h.shapes).is_empty());
        assert!(h.f().geo[0].tiles.is_empty());
        assert!(matches!(h.f().geo[2].tiles.as_slice(), [t] if t.label.is_some()));
    }

    #[test]
    fn the_text_cursor_takes_the_chosen_shape_or_the_modes() {
        use crate::caret::{tests::shown, Mode, Shape};
        let mut h = H::new("# Big\n\nplain **bold** end");
        h.key(Modifiers::NONE, Key::ArrowLeft);
        let line = shown(&h.ctx, &h.shapes).expect("a line");
        assert!(line.width() <= 3.0 && line.height() > 12.0, "{line:?}");
        h.settings.caret.shape = Shape::Block.id().to_owned();
        h.frame(Vec::new());
        let block = shown(&h.ctx, &h.shapes).expect("a block");
        assert!(block.width() > 5.0 && (block.left() - line.center().x).abs() <= 1.5, "{block:?} at {line:?}");

        // A mode's shape, on a character of the caret's field: the b of bold.
        let (sel, text) = (h.sel(), h.note.text.clone());
        h.ed.caret_mode = Some(Mode { shape: Shape::Underline, at: Some(6) });
        h.frame(Vec::new());
        let under = shown(&h.ctx, &h.shapes).expect("an underline");
        let Focus::Field(key) = sel.focus else { panic!("{sel:?}") };
        let glyph = h.f().geo[key.block].field(key).unwrap().galley.rows[0].glyphs[6].pos.x;
        let b = h.field_pos(key, vec2(glyph, 0.0)).x;
        assert!(under.height() <= 3.0 && (under.left() - b).abs() <= 1.0, "{under:?} at {b}");
        assert!(h.sel() == sel && h.note.text == text, "the caret itself stays");

        // A block on a heading is as large as its letters.
        h.ed.caret_mode = Some(Mode { shape: Shape::Block, at: None });
        h.click_end(FieldKey::body(0));
        let big = shown(&h.ctx, &h.shapes).expect("a block after the heading");
        assert!(big.height() > block.height() * 1.2 && big.width() > block.width(), "{big:?} and {block:?}");

        // While an input method composes, egui's own line follows its text.
        h.frame(vec![Event::Ime(egui::ImeEvent::Preedit { text: "か".into(), active_range_chars: None })]);
        h.frame(Vec::new());
        assert_eq!(shown(&h.ctx, &h.shapes), None, "none of ours");
    }

    /// A picture dropped on the note goes in at the caret as one step of
    /// formatted undo, and redo puts it back.
    #[test]
    fn a_dropped_picture_goes_in_at_the_caret_and_undoes_in_one_step() {
        let mut h = H::new("First line\nSecond line");
        h.click_end(FieldKey::body(0));
        h.ed.insert_image("![photo](<Week 3.assets/photo.png>)".into(), None);
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(h.note.text, "First line\n![photo](<Week 3.assets/photo.png>)\nSecond line");
        assert!(matches!(h.f().doc.blocks[1].kind, Kind::Image));
        // Typing goes on after the picture.
        h.typed("More");
        assert_eq!(h.note.text, "First line\n![photo](<Week 3.assets/photo.png>)\nMoreSecond line");
        h.key(Modifiers::COMMAND, Key::Z);
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "First line\nSecond line");
        h.key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        assert_eq!(h.note.text, "First line\n![photo](<Week 3.assets/photo.png>)\nSecond line");
    }

    /// Cmd+click on a picture's text in a line opens its file, like the
    /// source editor, rather than treating its address as a note.
    #[test]
    fn command_click_on_a_pictures_text_opens_its_file() {
        let mut h = H::new("see ![diagram](cell.png) now\n\nend");
        h.click_end(FieldKey::body(2));
        // The middle of "diagram", the picture's text.
        let fg = &h.f().geo[0].fields[0];
        let mid = fg.galley.pos_from_cursor(CCursor::new(7)).center().to_vec2();
        let pos = h.field_pos(FieldKey::body(0), mid);
        for pressed in [true, false] {
            h.frame_with(
                vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::COMMAND }],
                Modifiers::COMMAND,
            );
        }
        assert!(h.opened.is_empty(), "{:?}", h.opened);
        assert_eq!(h.images, [Request::Open(h.root.join("Biology/cell.png"))]);
    }

    /// A note with a 120×80 picture in it, its text, and frames until it
    /// is drawn.
    fn with_picture(tag: &str, note: &str) -> (H, PathBuf) {
        let root = folder_with_picture(tag);
        let mut h = H::new("Notes");
        h.root.clone_from(&root);
        h.note.text = note.into();
        h.frame(Vec::new());
        h.until("the picture", |h| !pictures(&h.shapes).is_empty());
        h.frame(Vec::new());
        (h, root)
    }

    /// Press at `from`, move to `to` in steps, and let go unless `keep`.
    fn drag(h: &mut H, from: Pos2, to: Pos2, keep: bool) {
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        h.frame(vec![Event::PointerMoved(from)]);
        h.frame(vec![button(from, true)]);
        for i in 1..=4 {
            h.frame(vec![Event::PointerMoved(from.lerp(to, i as f32 / 4.0))]);
        }
        h.frame(Vec::new());
        if !keep {
            h.frame(vec![button(to, false)]);
            h.frame(Vec::new());
            h.frame(Vec::new());
        }
    }

    const WORDS: &str = "Cells are the smallest unit of life, and every living thing is made of one or more of them, as the first microscopes showed. ";

    #[test]
    fn text_goes_beside_a_picture_at_a_side_and_on_below_it() {
        let text = WORDS.repeat(6);
        let (mut h, root) = with_picture("picture-beside", &format!("![cell|left](cell.png)\n{text}\n> A quote\n- item\n\n```\ncode\n```"));
        let shown = pictures(&h.shapes)[0];
        let (line, picture) = (&h.f().geo[1], &h.f().geo[0]);
        assert!(picture.height == 0.0 && line.top == picture.top, "the picture's own line takes no room");
        let rows = &line.fields[0].galley.rows;
        let starts: Vec<f32> = rows.iter().map(|r| r.pos.x).collect();
        assert!(starts[0] > 120.0 && *starts.last().unwrap() == 0.0, "{starts:?}");
        for row in rows {
            let at = h.f().origin.y + line.top + line.fields[0].text.y + row.pos.y;
            assert!(row.pos.x > 120.0 || at >= shown.bottom(), "never under the picture");
        }
        // A click in a row beside it, and one below, put the caret there.
        for row in [1, rows.len() - 1] {
            let line = &h.f().geo[1].fields[0];
            let r = &line.galley.rows[row];
            let at = r.pos.to_vec2() + vec2(r.glyphs[4].pos.x + 1.0, r.size.y / 2.0);
            let want = line.galley.cursor_from_pos(at).index.0;
            let pos = h.field_pos(FieldKey::body(1), at);
            h.click_at(pos);
            assert_eq!(h.sel(), Sel::caret(FieldKey::body(1), want));
        }
        h.typed("X");
        assert!(h.note.text.contains('X') && pictures(&h.shapes)[0] == shown, "typing moves no picture");
        // The caret's own layout goes around it too.
        let (_, galley, _) = h.f().galley.clone().expect("live");
        assert!(galley.rows[0].pos.x > 120.0);
        // Nor an item so far in that no room is left for its text.
        h.note.text = "![cell|left|400](cell.png)\n- a\n  - b\n    - c\n      - d\n".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(h.f().geo.iter().flat_map(|g| &g.fields).all(|f| f.beside.is_none() || f.wrap - f.beside.first_left() > 80.0));
        // Code never goes beside a picture; with the setting off, nothing does.
        h.note.text = "![cell|right](cell.png)\nShort\n- item\n```\ncode\n```".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        let shown = pictures(&h.shapes)[0];
        let bottom = shown.bottom() - h.f().origin.y;
        assert!(shown.right() > h.f().origin.x + 400.0);
        assert!(h.f().geo[2].top < bottom && h.f().geo[3].top >= bottom);
        h.settings.image_beside = false;
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(h.f().geo[1].top >= pictures(&h.shapes)[0].bottom() - h.f().origin.y);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pictures_corner_resizes_it_in_one_step() {
        let (mut h, root) = with_picture("picture-resize", "Text\n![cell](cell.png)\nMore");
        let shown = pictures(&h.shapes)[0];
        let corner = shown.right_bottom();
        drag(&mut h, corner, corner + vec2(120.0, 80.0), true);
        let wide = pictures(&h.shapes)[0];
        assert!((wide.width() - 240.0).abs() <= 2.0 && (wide.height() - 160.0).abs() <= 2.0, "{wide:?}");
        assert_eq!(h.note.text, "Text\n![cell](cell.png)\nMore", "nothing is written while it is held");
        h.frame(vec![Event::PointerButton { pos: corner + vec2(120.0, 80.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "Text\n![cell|240](cell.png)\nMore");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, "Text\n![cell](cell.png)\nMore");
        // From outside the picture, over text: none of that is selected.
        h.note.text = "![cell|right](cell.png)\nA line\nMore\nText\nto\nthe end".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        let corner = pictures(&h.shapes)[0].left_bottom() + vec2(-5.0, 5.0);
        drag(&mut h, corner, corner + vec2(-60.0, 40.0), false);
        assert!(h.note.text.starts_with("![cell|right|1") && h.sel().range.is_empty(), "{} {:?}", h.note.text, h.sel());
        h.note.text = "Text\n![cell](cell.png)\nMore".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        // Escape gives up.
        let corner = pictures(&h.shapes)[0].right_bottom();
        drag(&mut h, corner, corner + vec2(60.0, 40.0), true);
        h.key(Modifiers::NONE, Key::Escape);
        h.frame(vec![Event::PointerButton { pos: corner, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "Text\n![cell](cell.png)\nMore");
        assert_eq!(pictures(&h.shapes)[0].size(), vec2(120.0, 80.0));
        // And the setting turns it off.
        h.settings.image_mouse = false;
        drag(&mut h, corner, corner + vec2(60.0, 40.0), false);
        assert_eq!(h.note.text, "Text\n![cell](cell.png)\nMore");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_picture_is_dragged_to_another_line_or_side() {
        let note = "First\n![cell|left|100](cell.png)\nSecond\nThird\nFourth\nFifth\nSixth\nLast";
        let (mut h, root) = with_picture("picture-move", note);
        let at = pictures(&h.shapes)[0].center();
        let below = |h: &H, block: usize| h.f().origin + vec2(20.0, h.f().geo[block].top + h.f().geo[block].height - 2.0);
        let to = below(&h, 6);
        drag(&mut h, at, to, true);
        assert_eq!(h.note.text, note);
        h.frame(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, "First\nSecond\nThird\nFourth\nFifth\nSixth\n![cell|left|100](cell.png)\nLast");
        assert_eq!(h.sel(), Sel::block(6), "the picture stays selected");
        h.key(Modifiers::COMMAND, Key::Z);
        assert_eq!(h.note.text, note);
        h.frame(Vec::new());
        // Across the page, beside the line it is at.
        let at = pictures(&h.shapes)[0].center();
        let to = at + vec2(450.0, 3.0);
        drag(&mut h, at, to, false);
        assert_eq!(h.note.text, note.replace("left", "right"));
        // Held by its lower part, straight across again, or a slip of the
        // hand: it stays at its line.
        for (from, by, side) in [(vec2(50.0, 60.0), vec2(-450.0, 4.0), "left"), (vec2(50.0, 60.0), vec2(8.0, 5.0), "left")] {
            let at = pictures(&h.shapes)[0].min + from;
            drag(&mut h, at, at + by, false);
            assert_eq!(h.note.text, note.replace("left", side));
        }
        let at = pictures(&h.shapes)[0].center();
        drag(&mut h, at, at + vec2(450.0, 0.0), false);
        assert_eq!(h.note.text, note.replace("left", "right"));
        // Esc puts it back, also when something else took the key: egui
        // ends the drag, and the button is still down.
        let at = pictures(&h.shapes)[0].center();
        drag(&mut h, at, at + vec2(-450.0, 90.0), true);
        h.ctx.stop_dragging();
        h.frame(Vec::new());
        h.frame(vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.frame(Vec::new());
        assert_eq!(h.note.text, note.replace("left", "right"));
        // A click still only selects it.
        let at = pictures(&h.shapes)[0].center();
        h.click_at(at);
        assert_eq!(h.sel(), Sel::block(1));
        assert_eq!(h.note.text, note.replace("left", "right"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

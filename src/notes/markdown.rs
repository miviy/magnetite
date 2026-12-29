//! Markdown remains the source of truth. Editing styles retain every source
//! character, while the reading view uses the same tokens with markers hidden.
pub(crate) mod commands;
pub(crate) mod from_html;
pub(crate) mod html;
pub(crate) mod lists;
mod reading;
pub(crate) mod rich;

use super::{bullets::ListLook, code, math::dollars, syntax};
use crate::{model::Settings, theme};
use eframe::egui::{self, text::LayoutJob, Color32, FontId, Stroke, TextFormat};
use std::{borrow::Cow, collections::HashMap, ops::Range};

pub(crate) use reading::{aligned, aligned_at, render};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum List {
    Bullet,
    Number,
    Task,
    Quote,
}

impl List {
    fn prefix(self, number: usize) -> String {
        match self {
            Self::Bullet => "- ".into(),
            Self::Number => format!("{number}. "),
            Self::Task => "- [ ] ".into(),
            Self::Quote => "> ".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Block {
    Plain,
    Heading(u8),
    Item(List, bool),
    Rule,
    Table,
}
impl Block {
    pub(crate) fn list(self) -> Option<List> {
        match self {
            Self::Item(k, _) => Some(k),
            _ => None,
        }
    }
}

pub(crate) struct Structure {
    pub indent: usize,
    pub prefix: usize,
    pub kind: Block,
}

pub(crate) fn classify(line: &str) -> Structure {
    let rest = line.trim_start_matches([' ', '\t']);
    let indent = line.len() - rest.len();
    let set = |prefix, kind| Structure {
        indent,
        prefix,
        kind,
    };
    let trimmed = rest.trim_end();
    let bytes = rest.as_bytes();
    let count = bytes.iter().take_while(|b| **b == b'#').count();
    if !line[..indent].contains('\t')
        && indent <= 3
        && (1..=6).contains(&count)
        && (count == rest.len() || bytes[count].is_ascii_whitespace())
    {
        return set(
            count + usize::from(matches!(bytes.get(count), Some(b' ' | b'\t'))),
            Block::Heading(count as u8),
        );
    }
    if trimmed.len() >= 3
        && matches!(bytes.first(), Some(b'-' | b'*' | b'_'))
        && trimmed.bytes().all(|b| b == bytes[0])
    {
        return set(0, Block::Rule);
    }
    if let Some(tail) = rest.strip_prefix("> ") {
        return set(rest.len() - tail.len(), Block::Item(List::Quote, false));
    }
    if matches!(bytes.first(), Some(b'-' | b'+' | b'*')) && bytes.get(1) == Some(&b' ') {
        let tail = &rest[2..];
        if tail.starts_with("[ ] ") || tail.starts_with("[x] ") || tail.starts_with("[X] ") {
            return set(6, Block::Item(List::Task, !tail.starts_with("[ ]")));
        }
        return set(2, Block::Item(List::Bullet, false));
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && matches!(bytes.get(digits), Some(b'.' | b')'))
        && bytes.get(digits + 1) == Some(&b' ')
    {
        return set(digits + 2, Block::Item(List::Number, false));
    }
    set(
        0,
        if rest.starts_with('|') {
            Block::Table
        } else {
            Block::Plain
        },
    )
}

/// An open code fence: its character, run length, block-quote depth and
/// column.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fence(u8, usize, u8, usize);

/// Follows a note's lines from its start and tells which are in fenced code
/// blocks, with [`fenced_line`].
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Fences {
    open: Option<Fence>,
    /// A list item's column and the fence that its own line opens ("- ```").
    /// That isn't read as code, so nothing up to the fence that ends it may
    /// start any.
    beside: Option<(usize, Fence)>,
    /// How many of the lines to come are `$$`, by how many quotes they are in
    /// (the last: that many or more). It starts and ends an equation of
    /// several lines. Without one to end it, it is just text.
    marks: [u32; 4],
}

impl Fences {
    /// For the lines of `text`, from its start.
    pub(crate) fn of(text: &str) -> Self {
        let mut marks = [0; 4];
        if dollars::enabled() && text.contains("$$") {
            for depth in text.split('\n').filter(|line| line.contains("$$")).filter_map(marks_depth) {
                marks[depth] += 1;
            }
        }
        Self { marks, ..Self::default() }
    }

    /// Whether the open block, which `line` opened, is an equation.
    pub(crate) fn equation(&self, line: &str) -> bool {
        self.open.is_some_and(|f| f.0 == b'$' || (dollars::enabled() && fence_info(line) == "math"))
    }

    /// No code block is open.
    pub(crate) fn is_none(&self) -> bool {
        self.open.is_none()
    }

    /// How many columns in the fence of the open block is.
    pub(super) fn column(&self) -> usize {
        self.open.map_or(0, |f| f.3)
    }

    /// Whether `line`, outside code blocks, is in code that starts beside a
    /// list item's marker.
    fn in_beside(&mut self, line: &str) -> bool {
        let rest = line.trim_start_matches([' ', '\t']);
        let Some(first) = rest.trim_end().bytes().next() else { return false };
        let item = matches!(first, b'-' | b'+' | b'*') || first.is_ascii_digit();
        if self.beside.is_none() && !item {
            return false;
        }
        let column = lists::columns(&line[..line.len() - rest.len()]);
        if let Some((_, fence)) = self.beside.filter(|&(marker, _)| column > marker) {
            if ends_fence(rest, fence) {
                self.beside = None;
            }
            return true;
        }
        let b = classify(line);
        let text = &line[b.indent + b.prefix..];
        self.beside = (item && b.kind.list().is_some()).then(|| fence_marker(text)).flatten().map(|fence| (column, fence));
        false
    }
}

/// How many quotes a `$$` line is in, as [`Fences::marks`] counts them.
fn marks_depth(line: &str) -> Option<usize> {
    let (depth, rest) = quote_prefix(line);
    dollars::is_marks(rest).then_some(usize::from(depth).min(3))
}

impl From<Fence> for Fences {
    fn from(open: Fence) -> Self {
        Self { open: Some(open), ..Self::default() }
    }
}

/// Strip leading block-quote markers ("> > text"): (depth, rest of line). The
/// first may be as far in as the list item it is in.
pub(crate) fn quote_prefix(line: &str) -> (u8, &str) {
    let mut rest = line;
    let mut depth = 0u8;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if (depth > 0 && rest.len() - trimmed.len() > 3) || depth == u8::MAX {
            break;
        }
        match trimmed.strip_prefix('>') {
            Some(after) => {
                rest = after.strip_prefix(' ').unwrap_or(after);
                depth += 1;
            }
            None => break,
        }
    }
    (depth, rest)
}

/// Whether `line` opens or closes a code fence, quoted or not.
pub(crate) fn is_fence_line(line: &str) -> bool {
    fence_marker(line).is_some()
}

/// It may be as far in as the list item it is in needs.
fn fence_marker(line: &str) -> Option<Fence> {
    let (depth, line) = quote_prefix(line);
    let s = line.trim_start_matches([' ', '\t']);
    let column = lists::columns(&line[..line.len() - s.len()]);
    let first = *s.as_bytes().first()?;
    if first == b'$' {
        return (dollars::enabled() && dollars::is_marks(s)).then_some(Fence(first, 2, depth, column));
    }
    if !matches!(first, b'`' | b'~') {
        return None;
    }
    let n = s.bytes().take_while(|b| *b == first).count();
    if n < 3 || (first == b'`' && s[n..].contains('`')) {
        return None;
    }
    Some(Fence(first, n, depth, column))
}

/// Whether `line` is a fence that ends the code `open` started. One that is
/// four columns further in doesn't.
fn ends_fence(line: &str, open: Fence) -> bool {
    fence_marker(line).is_some_and(|mark| {
        mark.0 == open.0 && mark.1 >= open.1 && mark.2 == open.2 && (mark.3 <= open.3 + 3 || mark.0 == b'$') && quote_prefix(line).1.trim().len() == mark.1
    })
}

/// Advance the fence state over `line`; true when the line belongs to a
/// fenced code block (including its fence lines). A fence opened inside a
/// block quote ends with the quote.
pub(super) fn fenced_line(line: &str, state: &mut Fences) -> bool {
    if state.marks != [0; 4] {
        if let Some(depth) = marks_depth(line) {
            state.marks[depth] = state.marks[depth].saturating_sub(1);
        }
    }
    if let Some(open) = state.open {
        if open.2 > 0 && quote_prefix(line).0 < open.2 {
            state.open = None;
        }
    }
    if let Some(open) = state.open {
        if ends_fence(line, open) {
            state.open = None;
        }
        return true;
    }
    if state.in_beside(line) {
        return false;
    }
    if let Some(open) = fence_marker(line).filter(|f| f.0 != b'$' || state.marks[usize::from(f.2).min(3)] > 0) {
        *state = Fences { marks: state.marks, ..Fences::from(open) };
    }
    state.open.is_some()
}

/// The info string of a line that opens a code fence.
pub(crate) fn fence_info(line: &str) -> &str {
    quote_prefix(line).1.trim_start().trim_start_matches(['`', '~', '$']).trim()
}

/// The info string of the last code block that starts in `text`.
pub(crate) fn last_code_info(text: &str) -> Option<&str> {
    let mut fence = Fences::of(text);
    let mut last = None;
    for line in text.lines() {
        let before = fence.open;
        fenced_line(line, &mut fence);
        // A fence in a quote can end and another open on one line.
        if fence.open.is_some() && fence.open != before && !fence.equation(line) {
            last = Some(fence_info(line));
        }
    }
    last
}

/// The code block whose code (or closing fence) byte `at` is in: its info
/// string and where its code is. An equation isn't one.
pub(crate) fn code_at(text: &str, at: usize) -> Option<(&str, code::Body)> {
    let mut fence = Fences::of(text);
    let mut open: Option<(&str, usize)> = None;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        let start = end;
        end += line.len();
        let before = fence;
        fenced_line(line, &mut fence);
        if fence.open == before.open {
            continue;
        }
        // The block before this line ends here, whether by its own fence or
        // because the quote it is in does.
        if let Some((info, from)) = open.take() {
            let quotes = fence_depth(before);
            let quoted = quotes > 0 && quote_prefix(line).0 < quotes;
            let last = if quoted { start.saturating_sub(1).max(from) } else { end - usize::from(line.ends_with('\n')) };
            if (from..=last).contains(&at) {
                return Some((info, code::Body { at: from..start, quotes }));
            }
        }
        if fence.open.is_some() {
            if end > at {
                return None;
            }
            open = (!fence.equation(line)).then(|| (fence_info(line), end));
        }
    }
    let (info, from) = open.filter(|(_, from)| text[..*from].ends_with('\n') && at >= *from)?;
    Some((info, code::Body { at: from..text.len(), quotes: fence_depth(fence) }))
}

/// The equation byte `at` is in or beside, and its source: `$…$` in its line,
/// or one of lines of its own.
pub(crate) fn equation_at(text: &str, at: usize) -> Option<(Range<usize>, Cow<'_, str>)> {
    if !dollars::enabled() || !text.contains('$') && !text.contains("math") {
        return None;
    }
    let mut fence = Fences::of(text);
    let mut open: Option<(usize, usize)> = None;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        let start = end;
        end += line.len();
        let before = fence;
        let fenced = fenced_line(line, &mut fence);
        if fence.open != before.open {
            if let Some((whole, from)) = open.take().filter(|(whole, _)| (*whole..end).contains(&at)) {
                let quotes = fence_depth(before);
                let quoted = quotes > 0 && quote_prefix(line).0 < quotes;
                let body = text[from..start].lines().map(|l| code_line(l, quotes, before.column())).collect::<Vec<_>>().join("\n");
                return (!quoted).then_some((whole..start + line.trim_end().len(), body.into()));
            }
            open = (fence.open.is_some() && fence.equation(line)).then_some((start, end));
        }
        let here = (start..end).contains(&at) || at == end && end == text.len();
        if here && !fenced && before.is_none() {
            let mut found = None;
            let table = classify(line).kind == Block::Table;
            inline(line.trim_end_matches(['\r', '\n']), |span| {
                let Ink::Math(display) = span.ink else { return };
                let marks = 1 + usize::from(display);
                let from = start + span.text.as_ptr() as usize - line.as_ptr() as usize;
                let whole = from - marks..from + span.text.len() + marks;
                if (whole.start..=whole.end).contains(&at) {
                    let tex = if table { reading::decode_pipes(span.text) } else { span.text.into() };
                    found = Some((whole, tex));
                }
            });
            return found;
        }
        if start > at && open.is_none() {
            return None;
        }
    }
    None
}

/// `line` without its first block-quote marker (unchanged when it has none).
pub(crate) fn quote_prefix_once(line: &str) -> &str {
    match line.trim_start_matches([' ', '\t']).strip_prefix('>') {
        Some(after) => after.strip_prefix(' ').unwrap_or(after),
        None => line,
    }
}

/// A line of code as it reads: without the markers of the `quotes` block
/// quotes it is in, and without the indentation it shares with its fence,
/// which is `column` columns in.
pub(crate) fn code_line(line: &str, quotes: u8, column: usize) -> &str {
    let line = (0..quotes).fold(line, |line, _| quote_prefix_once(line));
    let mut at = 0;
    let own = line.find(|c| {
        let next = match c {
            ' ' => at + 1,
            '\t' => (at / 4 + 1) * 4,
            _ => return true,
        };
        let past = next > column;
        at = next;
        past
    });
    &line[own.unwrap_or(line.len())..]
}

/// Block-quote depth of an open fence (0 when none or unquoted).
pub(crate) fn fence_depth(state: Fences) -> u8 {
    state.open.map_or(0, |f| f.2)
}

/// Whether `line`, which follows `prefix`, is inside a fenced code block
/// (not counting its own fence markers). A fence opened inside a block
/// quote ends when `line` leaves the quote.
pub(crate) fn inside_code(prefix: &str, line: &str) -> bool {
    let mut state = Fences::default();
    for line in prefix.lines() {
        fenced_line(line, &mut state);
    }
    state.open.is_some_and(|open| open.2 == 0 || quote_prefix(line).0 >= open.2)
}

/// The paragraph style begins after any enclosing list or quote marker.
pub(crate) fn paragraph_style(line: &str) -> Structure {
    let outer = classify(line);
    if outer.kind.list().is_none() {
        return outer;
    }
    let offset = outer.indent + outer.prefix;
    let mut inner = classify(&line[offset..]);
    inner.indent += offset;
    inner
}

/// ATX headings accept an optional run of closing hashes after whitespace.
pub(crate) fn heading_title(body: &str) -> Option<&str> {
    let title = body.trim();
    let before_hashes = title.trim_end_matches('#');
    let title = if before_hashes.len() < title.len()
        && (before_hashes.is_empty() || before_hashes.ends_with(char::is_whitespace))
    {
        before_hashes.trim_end()
    } else {
        title
    };
    (!title.is_empty()).then_some(title)
}

pub(crate) fn outline(text: &str) -> Vec<(u8, String, usize)> {
    let mut headings = Vec::new();
    let mut fence = Fences::of(text);
    let mut cursor = 0;
    for line in text.split_inclusive('\n') {
        if !fenced_line(line, &mut fence) {
            let b = paragraph_style(line);
            if let Block::Heading(n) = b.kind {
                if let Some(title) = heading_title(&line[b.indent + b.prefix..]) {
                    headings.push((n, title.to_owned(), cursor));
                }
            }
        }
        cursor += line.chars().count();
    }
    headings
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Style {
    /// Of body text, as drawn: the zoom is in it.
    pub(crate) size: f32,
    /// The zoom, for the lengths that don't come from the text size.
    pub(crate) zoom: f32,
    pub(crate) text: Color32,
    pub(crate) weak: Color32,
    pub(crate) accent: Color32,
    pub(crate) link: Color32,
    /// Links that lead nowhere (a missing note or heading).
    pub(crate) broken: Color32,
    pub(crate) code_bg: Color32,
    pub(crate) highlight: Color32,
    pub(crate) find: Color32,
    pub(crate) lists: ListLook,
    /// Table columns are where their divider row puts them.
    pub(crate) columns: bool,
    pub(crate) code: code::Look,
}

impl Style {
    /// How an equation in text `like` this is drawn.
    pub(crate) fn math(&self, like: &TextFormat) -> super::math::Look {
        // The page contrasts with its text.
        let on = if like.background == Color32::TRANSPARENT { crate::widgets::contrast_text(self.text) } else { like.background };
        super::math::Look { font: like.font_id.clone(), color: like.color, broken: self.broken, on }
    }

    /// Height of a line of body text, which is also the spacing of the
    /// notebook paper rules below the text.
    pub(crate) fn line_height(&self, ui: &egui::Ui) -> f32 {
        ui.fonts_mut(|fonts| fonts.row_height(&theme::note(self.size)))
    }

    /// `size`: of body text.
    pub(crate) fn from_ui(ui: &egui::Ui, size: f32, settings: &Settings) -> Self {
        let v = ui.visuals();
        let dark = v.dark_mode;
        let size = size.clamp(9.0, 48.0);
        Self {
            size,
            zoom: 1.0,
            text: v.text_color(),
            weak: v.weak_text_color(),
            accent: v.hyperlink_color,
            link: v.hyperlink_color,
            broken: v.error_fg_color,
            code_bg: v.code_bg_color,
            highlight: if dark {
                Color32::from_rgb(100, 81, 18)
            } else {
                Color32::from_rgb(255, 229, 132)
            },
            find: if dark {
                Color32::from_rgb(117, 77, 35)
            } else {
                Color32::from_rgb(255, 202, 127)
            },
            lists: ListLook::default(),
            columns: settings.editor_align_columns,
            code: code::Look::new(&theme::current(ui), theme::code_fill(&theme::current(ui), dark), size, &settings.code_blocks),
        }
    }

    /// The same, `zoom` times as large.
    pub(crate) fn zoomed(self, zoom: f32) -> Self {
        Self { size: self.size * zoom, zoom, code: self.code.zoomed(zoom), ..self }
    }

    pub(crate) fn with_lists(self, lists: ListLook) -> Self {
        Self { lists, ..self }
    }
}

#[derive(Clone, Copy, Default)]
struct Face {
    bold: bool,
    italic: bool,
    strike: bool,
    highlight: bool,
    code: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ink<'a> {
    Body,
    Marker,
    Link(&'a str),
    Code,
    /// The alt text of an image embed, with the raw destination.
    Image(&'a str),
    /// The source of an equation, and whether it is a displayed one.
    Math(bool),
}

#[derive(Clone, Copy)]
struct Span<'a> {
    text: &'a str,
    ink: Ink<'a>,
    face: Face,
}

#[derive(Clone, Copy)]
enum Piece<'a> {
    Text(Ink<'a>),
    Delimiter { index: usize, paired: bool },
}
struct Token<'a> {
    text: &'a str,
    piece: Piece<'a>,
}

/// Avoid looking ahead to the same delimiter for each unmatched opening
/// bracket (a pasted page of '[' characters must stay cheap to lay out).
#[derive(Default)]
struct Lookahead {
    cached: Option<usize>,
}
impl Lookahead {
    fn next(&mut self, s: &str, start: usize, target: &str) -> Option<usize> {
        if self.cached.is_none_or(|i| i < start) {
            self.cached = Some(s[start..].find(target).map_or(usize::MAX, |n| n + start));
        }
        self.cached.filter(|i| *i != usize::MAX)
    }
}

/// Index matched punctuation once per line when a link is encountered.
pub(crate) fn pairs(text: &str, open: u8, close: u8) -> HashMap<usize, usize> {
    let mut stack = Vec::new();
    let mut pairs = HashMap::new();
    let mut bytes = text.bytes().enumerate().peekable();
    while let Some((at, b)) = bytes.next() {
        if b == b'\\' && bytes.peek().is_some_and(|(_, c)| c.is_ascii_punctuation()) {
            bytes.next();
        } else if b == open {
            stack.push(at);
        } else if b == close {
            if let Some(start) = stack.pop() {
                pairs.insert(start, at);
            }
        }
    }
    pairs
}

/// Code spans are closed by a run with exactly the opening run's length.
fn backticks(text: &str) -> HashMap<usize, usize> {
    let mut bytes = text.bytes().enumerate().peekable();
    let mut next_by_start = HashMap::new();
    let mut previous = HashMap::new();
    while let Some((start, b)) = bytes.next() {
        if b != b'`' {
            continue;
        }
        let mut len = 1;
        while bytes.next_if(|(_, c)| *c == b'`').is_some() {
            len += 1;
        }
        if let Some(last) = previous.insert(len, start) {
            next_by_start.insert(last, start);
        }
    }
    next_by_start
}

/// Whether `c` can't be in a web address.
fn ends_url(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | ']' | '\'' | '"')
}

fn bare_url(tail: &str) -> Option<&str> {
    if !tail.starts_with("http://") && !tail.starts_with("https://") {
        return None;
    }
    let end = tail
        .find(ends_url)
        .unwrap_or(tail.len());
    let mut url = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
    let open = url.bytes().filter(|&c| c == b'(').count();
    let close = url.bytes().filter(|&c| c == b')').count();
    let extra = close
        .saturating_sub(open)
        .min(url.len() - url.trim_end_matches(')').len());
    url = &url[..url.len() - extra];
    commands::is_web_url(url).then_some(url)
}

/// The visible text of an inline paragraph, using the same Markdown rules
/// as reading view for labels, code, escapes and emphasis.
/// The text a line shows, without markup or images.
pub(super) fn visible_inline(line: &str) -> String {
    let mut plain = String::new();
    inline(line, |span| {
        if !matches!(span.ink, Ink::Marker | Ink::Image(_)) {
            plain.push_str(span.text);
        }
    });
    plain
}

/// Gives `emit` the text a reader sees in bytes `within` of one field's
/// inline Markdown, as formatted editing shows it, piece by piece: no
/// markup, no image descriptions and no equations.
pub(super) fn visible_parts(s: &str, within: Range<usize>, mut emit: impl FnMut(&str)) {
    // Most text has nothing for the tokenizer to find.
    let marks = |b: u8| matches!(b, b'\\' | b'`' | b'[' | b'<' | b'*' | b'_' | b'~' | b'=' | b'$');
    if !s.bytes().any(marks) {
        emit(s.get(within).unwrap_or_default());
        return;
    }
    inline(s, |span| {
        if matches!(span.ink, Ink::Marker | Ink::Image(_) | Ink::Math(_)) {
            return;
        }
        let at = span.text.as_ptr() as usize - s.as_ptr() as usize;
        let from = within.start.max(at) - at;
        let to = within.end.saturating_sub(at).min(span.text.len());
        match span.text.get(from..to) {
            // A label keeps its backslash escapes in the source.
            Some(part) if matches!(span.ink, Ink::Link(_)) => emit(&reading::unescape(part)),
            Some(part) => emit(part),
            None => {}
        }
    });
}

/// A line of text as code: as it is written, without the backslashes that
/// keep its characters from being markup.
pub(super) fn unescaped(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    inline(line, |span| {
        if !(span.ink == Ink::Marker && span.text == "\\") {
            out.push_str(span.text);
        }
    });
    out
}

thread_local! {
    /// Settings > Notes > Text highlighting.
    static HIGHLIGHTING: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Whether `==text==` is highlighted text. Off, its `=` are plain characters
/// to everything that reads or writes Markdown.
pub(crate) fn highlighting() -> bool {
    HIGHLIGHTING.get()
}

/// Turn highlighting on or off; whether that changed it. What was read from
/// Markdown before is out of date then (`EditorState::read_again`).
pub(crate) fn set_highlighting(on: bool) -> bool {
    HIGHLIGHTING.replace(on) != on
}

/// `read` as if highlighting were on.
pub(crate) fn with_highlighting<T>(read: impl FnOnce() -> T) -> T {
    let was = HIGHLIGHTING.replace(true);
    let out = read();
    HIGHLIGHTING.set(was);
    out
}

/// Whether signs at `start..end` of `s` stand right between two things.
fn between_things(s: &str, start: usize, end: usize) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    s[..start].ends_with(|c| word(c) || matches!(c, ')' | ']')) && s[end..].starts_with(|c| word(c) || matches!(c, '(' | '['))
}

/// Whether the `===` at `at` compares: it stands between two things, and
/// the next `==` doesn't end a highlight begun here (`E===mc2==`).
fn strictly_compares(s: &str, at: usize) -> bool {
    let rest = &s[at + 3..];
    between_things(s, at, at + 3)
        && !rest.find("==").is_some_and(|i| {
            let end = at + 3 + i + 2;
            !rest[..i].ends_with(char::is_whitespace) && !s[end..].starts_with('=') && !between_things(s, end - 2, end)
        })
}

/// Whether the `==` at `first` and at `second` compare things, as in
/// `if a==b and c==d`, rather than highlight what is between them: both
/// stand right between two things, and a word or sign joins the two
/// comparisons (a comma could be in highlighted text). Anything less certain is a highlight, or an edit next to one
/// could lose it.
fn comparisons(s: &str, first: usize, second: usize) -> bool {
    let between = &s[first + 2..second];
    between_things(s, first, first + 2)
        && between_things(s, second, second + 2)
        && between.contains(char::is_whitespace)
        && between.split_whitespace().any(|w| matches!(w, "and" | "or" | "&&" | "||" | "&" | "|"))
}

fn inline<'a>(s: &'a str, mut emit: impl FnMut(Span<'a>)) {
    let highlighting = highlighting();
    const MARKERS: [&str; 8] = ["***", "___", "**", "__", "*", "_", "~~", "=="];
    let mut tokens = Vec::new();
    let mut openings = [None::<usize>; MARKERS.len()];
    let mut brackets = None;
    let mut wikiclose = Lookahead::default();
    let mut parens = None;
    let mut code_runs = None;
    let mut pos = 0;
    let mut plain = 0;
    macro_rules! finish_plain {
        () => {
            if plain < pos {
                tokens.push(Token {
                    text: &s[plain..pos],
                    piece: Piece::Text(Ink::Body),
                });
            }
        };
    }
    macro_rules! push {
        ($slice:expr,$ink:expr) => {
            tokens.push(Token {
                text: $slice,
                piece: Piece::Text($ink),
            })
        };
    }
    while pos < s.len() {
        let tail = &s[pos..];
        let c = tail.chars().next().expect("nonempty suffix");
        if c == '\\' && tail.as_bytes().get(1).is_some_and(u8::is_ascii_punctuation) {
            finish_plain!();
            push!(&s[pos..pos + 1], Ink::Marker);
            push!(&s[pos + 1..pos + 2], Ink::Body);
            pos += 2;
            plain = pos;
            continue;
        }
        if c == '`' {
            let len = tail.bytes().take_while(|b| *b == b'`').count();
            if let Some(&end) = code_runs.get_or_insert_with(|| backticks(s)).get(&pos) {
                finish_plain!();
                push!(&s[pos..pos + len], Ink::Marker);
                push!(&s[pos + len..end], Ink::Code);
                push!(&s[end..end + len], Ink::Marker);
                pos = end + len;
                plain = pos;
            } else {
                pos += len;
            }
            continue;
        }
        if c == '$' {
            let len = tail.bytes().take_while(|b| *b == b'$').count();
            let Some(math) = dollars::span(s, pos) else {
                pos += len;
                continue;
            };
            let marks = math.marks();
            finish_plain!();
            push!(&s[pos..pos + marks], Ink::Marker);
            push!(&s[pos + marks..math.end], Ink::Math(math.display));
            push!(&s[math.end..math.end + marks], Ink::Marker);
            pos = math.end + marks;
            plain = pos;
            continue;
        }
        if let Some(end) = tail
            .starts_with("[[")
            .then(|| wikiclose.next(s, pos + 2, "]]"))
            .flatten()
        {
            let target = &s[pos + 2..end];
            finish_plain!();
            push!(&s[pos..pos + 2], Ink::Marker);
            if let Some((written, label)) = target.split_once('|') {
                // In a table the separator is written `\|`; no note's name
                // ends in a backslash.
                let destination = written.strip_suffix('\\').unwrap_or(written);
                push!(&target[..written.len() + 1], Ink::Marker);
                push!(label, Ink::Link(destination));
            } else {
                push!(target, Ink::Link(target));
            }
            push!(&s[end..end + 2], Ink::Marker);
            pos = end + 2;
            plain = pos;
            continue;
        }
        let image = tail.starts_with("![");
        let label_end = if c == '[' || image {
            brackets
                .get_or_insert_with(|| pairs(s, b'[', b']'))
                .get(&(pos + usize::from(image)))
                .copied()
        } else {
            None
        };
        if let Some((middle, end)) =
            label_end
                .filter(|&i| s[i + 1..].starts_with('('))
                .and_then(|i| {
                    parens
                        .get_or_insert_with(|| pairs(s, b'(', b')'))
                        .get(&(i + 1))
                        .map(|&end| (i, end))
                })
        {
            let label_start = pos + 1 + usize::from(image);
            let link = &s[middle + 2..end];
            finish_plain!();
            push!(&s[pos..label_start], Ink::Marker);
            push!(
                &s[label_start..middle],
                if image { Ink::Image(link) } else { Ink::Link(link) }
            );
            push!(&s[middle..end + 1], Ink::Marker);
            pos = end + 1;
            plain = pos;
            continue;
        }
        // An autolink ends at the first '>'; a nested '<' or whitespace rules it
        // out, which also keeps a line of repeated '<' linear to scan.
        if let Some(end) = (c == '<')
            .then(|| s[pos + 1..].find(|ch: char| ch == '<' || ch == '>' || ch.is_whitespace()))
            .flatten()
            .map(|n| pos + 1 + n)
            .filter(|&i| s.as_bytes()[i] == b'>' && commands::is_web_url(&s[pos + 1..i]))
        {
            finish_plain!();
            push!(&s[pos..pos + 1], Ink::Marker);
            push!(&s[pos + 1..end], Ink::Link(&s[pos + 1..end]));
            push!(&s[end..end + 1], Ink::Marker);
            pos = end + 1;
            plain = pos;
            continue;
        }
        let mut link = bare_url(tail);
        if link.is_some() {
            // Marks that end a style begun before the address aren't in it.
            let mut open = openings.map(|at| at.is_some());
            while let Some((n, rest)) = link.and_then(|link| {
                (0..MARKERS.len()).filter(|&n| open[n]).find_map(|n| Some((n, link.strip_suffix(MARKERS[n])?)))
            }) {
                open[n] = false;
                link = bare_url(rest);
            }
        }
        if let Some(link) = link {
            finish_plain!();
            push!(link, Ink::Link(link));
            pos += link.len();
            plain = pos;
            continue;
        }
        if !matches!(c, '*' | '_' | '~' | '=') || c == '=' && !highlighting {
            pos += c.len_utf8();
            continue;
        }
        if c == '=' {
            // More than three draw a line. Three compare, unless they are at
            // the edge of a highlight that starts or ends with one.
            let run = tail.bytes().take_while(|b| *b == b'=').count();
            if run != 2 && (run != 3 || openings[7].is_none() && strictly_compares(s, pos)) {
                pos += run;
                continue;
            }
        }
        let prev = s[..pos].chars().next_back();
        // When a run can close nested styles, close the innermost open style first.
        let closing = if prev.is_some_and(|x| !x.is_whitespace()) {
            MARKERS
                .iter()
                .enumerate()
                .filter(|(_, m)| tail.starts_with(**m))
                .filter_map(|(i, _)| openings[i].map(|at| (at, i)))
                .max()
                .map(|(_, i)| i)
        } else {
            None
        };
        if let Some(n) = closing.or_else(|| MARKERS.iter().position(|m| tail.starts_with(m))) {
            let mark = MARKERS[n];
            let after = pos + mark.len();
            let next = s[after..].chars().next();
            let intraword = c == '_'
                && prev.is_some_and(char::is_alphanumeric)
                && next.is_some_and(char::is_alphanumeric);
            if !intraword {
                finish_plain!();
                let mut paired = false;
                let compares = c == '='
                    && openings[n].is_some_and(|at| {
                        let open = tokens[at].text.as_ptr() as usize - s.as_ptr() as usize;
                        comparisons(s, open, pos)
                    });
                if openings[n].is_some() && prev.is_some_and(|x| !x.is_whitespace()) && !compares {
                    let start = openings[n].take().expect("opening delimiter checked");
                    tokens[start].piece = Piece::Delimiter {
                        index: n,
                        paired: true,
                    };
                    paired = true;
                } else if next.is_some_and(|x| !x.is_whitespace()) {
                    openings[n] = Some(tokens.len());
                }
                tokens.push(Token {
                    // A slice of the line (not the constant) so every span
                    // knows where it came from.
                    text: &s[pos..after],
                    piece: Piece::Delimiter { index: n, paired },
                });
                pos = after;
                plain = pos;
                continue;
            }
        }
        pos += c.len_utf8();
    }
    finish_plain!();
    let mut flags = [false; MARKERS.len()];
    for t in tokens {
        let ink = match t.piece {
            Piece::Text(ink) => ink,
            Piece::Delimiter {
                index,
                paired: true,
            } => {
                flags[index] = !flags[index];
                Ink::Marker
            }
            Piece::Delimiter { .. } => Ink::Body,
        };
        let face = Face {
            bold: flags[..4].iter().any(|x| *x),
            italic: flags[0] || flags[1] || flags[4] || flags[5],
            strike: flags[6],
            highlight: flags[7],
            code: matches!(ink, Ink::Code | Ink::Image(_)),
        };
        emit(Span {
            text: t.text,
            ink,
            face,
        });
    }
}

/// The largest heading, in sizes of the note's text.
pub(crate) const LARGEST: f32 = 1.9;

impl Style {
    fn format(&self, kind: Block, span: Span<'_>) -> TextFormat {
        let heading = if let Block::Heading(n) = kind { n } else { 0 };
        let checked = self.lists.cross_out && matches!(kind, Block::Item(List::Task, true));
        let size = self.size
            * match heading {
                1 => LARGEST,
                2 => 1.55,
                3 => 1.3,
                4..=6 => 1.1,
                _ => 1.0,
            };
        let color = match span.ink {
            Ink::Marker => self.weak,
            Ink::Link(_) => self.link,
            Ink::Math(_) => self.accent,
            _ if checked || kind == Block::Rule => self.weak,
            _ => self.text,
        };
        TextFormat {
            font_id: if span.face.code || kind == Block::Table {
                FontId::monospace(size)
            } else if heading > 0 {
                theme::heading(size)
            } else if span.face.bold {
                theme::note_bold(size)
            } else {
                theme::note(size)
            },
            color,
            italics: span.face.italic || matches!(kind, Block::Item(List::Quote, _)),
            strikethrough: if checked || span.face.strike {
                Stroke::new(1.0, color)
            } else {
                Stroke::NONE
            },
            underline: if matches!(span.ink, Ink::Link(_)) {
                Stroke::new(1.0, color)
            } else {
                Stroke::NONE
            },
            background: if span.face.code {
                self.code_bg
            } else if span.face.highlight {
                self.highlight
            } else {
                Color32::TRANSPARENT
            },
            ..Default::default()
        }
    }
}

fn plain_span<'a>(text: &'a str, ink: Ink<'a>) -> Span<'a> {
    Span {
        text,
        ink,
        face: Face {
            code: ink == Ink::Code,
            ..Default::default()
        },
    }
}

/// Case insensitive Unicode search. Match positions refer to original bytes,
/// even when lowercase expansion changes length (e.g. İ).
pub(crate) fn matches(text: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    if text.is_ascii() && needle.is_ascii() {
        return text
            .to_ascii_lowercase()
            .match_indices(&needle.to_ascii_lowercase())
            .map(|(p, s)| p..p + s.len())
            .collect();
    }
    // Unicode lowercasing of a whole string depends on surrounding text for
    // Greek sigma. Apply the same scalar folding to query and source.
    let fold = |c: char| c.to_lowercase().map(|c| if c == 'ς' { 'σ' } else { c });
    let mut folded = String::with_capacity(text.len());
    let mut boundaries = Vec::with_capacity(text.len().min(8192));
    for (source, c) in text.char_indices() {
        boundaries.push((folded.len(), source));
        folded.extend(fold(c));
    }
    boundaries.push((folded.len(), text.len()));
    let needle: String = needle.chars().flat_map(fold).collect();
    folded
        .match_indices(&needle)
        .filter_map(|(start, s)| {
            let a = boundaries.binary_search_by_key(&start, |p| p.0).ok()?;
            let b = boundaries
                .binary_search_by_key(&(start + s.len()), |p| p.0)
                .ok()?;
            Some(boundaries[a].1..boundaries[b].1)
        })
        .collect()
}

/// Appends spans of source text to a layout job, marking find matches.
/// Each span continues exactly where the previous one ended, so positions
/// in the job are positions in the source.
pub(crate) struct Paint {
    hits: Vec<Range<usize>>,
    next: usize,
    active: Option<Range<usize>>,
    find: Color32,
    /// Body text: underlines the current match, and replaces colours that
    /// don't read on the Find colour.
    text: Color32,
}

impl Paint {
    pub(crate) fn new(text: &str, found: &[Range<usize>], active: Option<usize>, style: &Style) -> Self {
        // TextEdit can call its layouter again with a freshly edited buffer
        // during the same frame, before the find panel recomputes its ranges.
        let valid = |r: &Range<usize>| r.start < r.end && text.get(r.clone()).is_some();
        Self {
            hits: found.iter().filter(|r| valid(r)).cloned().collect(),
            next: 0,
            active: active.and_then(|i| found.get(i)).filter(|r| valid(r)).cloned(),
            find: style.find,
            text: style.text,
        }
    }

    /// Marks nothing.
    pub(crate) fn none() -> Self {
        Self { hits: Vec::new(), next: 0, active: None, find: Color32::TRANSPARENT, text: Color32::TRANSPARENT }
    }

    pub(crate) fn append(&mut self, job: &mut LayoutJob, text: &str, format: &TextFormat) {
        let base = job.text.len();
        let end = base + text.len();
        let mut start = base;
        while start < end {
            while self.hits.get(self.next).is_some_and(|r| r.end <= start) {
                self.next += 1;
            }
            let hit = self.hits.get(self.next);
            let in_match = hit.is_some_and(|r| r.start <= start && start < r.end);
            let stop = hit.map_or(end, |r| end.min(if in_match { r.end } else { r.start }));
            let mut f = format.clone();
            if in_match {
                f.background = self.find;
                // Theme colours such as a broken link's can be hard to read
                // on the fixed Find colour: those turn to the body text's.
                if crate::widgets::text_contrast(f.color, self.find).abs() < 45.0 {
                    f.color = crate::widgets::readable_on(self.text, self.find);
                }
                if hit == self.active.as_ref() {
                    f.underline = Stroke::new(2.0, self.text);
                }
            }
            job.append(&text[start - base..stop - base], 0.0, f);
            start = stop;
        }
    }
}

/// What [`highlight_with`] draws next.
enum Part<'a> {
    /// Text, the kind of line it is on, and whether it is in the accent colour.
    Span(Span<'a>, Block, bool),
    /// The code of a block in a language with colours.
    Code(&'a str, &'static syntax::Language),
}

/// [`highlight_with`] marking no link as broken (the editor and previews go
/// through `Format::highlight`).
#[cfg(test)]
pub(crate) fn highlight(
    text: &str,
    style: Style,
    found: &[Range<usize>],
    active: Option<usize>,
) -> LayoutJob {
    highlight_with(text, style, found, active, &|_| false)
}

/// [`highlight`], drawing the links for which `broken` returns true (given
/// the link's destination as written) in the warning colour.
pub(crate) fn highlight_with(
    text: &str,
    style: Style,
    found: &[Range<usize>],
    active: Option<usize>,
    broken: &dyn Fn(&str) -> bool,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.text.reserve(text.len());
    let mut paint = Paint::new(text, found, active, &style);
    let mut append = |part: Part<'_>| {
        let (span, block, accent) = match part {
            Part::Span(span, block, accent) => (span, block, accent),
            Part::Code(code, language) => {
                let base = style.format(Block::Plain, plain_span(code, Ink::Code));
                style.code.append(&mut job, &mut paint, code, Some(language), &base, code::lit(code));
                return;
            }
        };
        let mut format = style.format(block, span);
        if let Ink::Link(dest) = span.ink {
            if broken(dest) {
                format.color = style.broken;
                format.underline = Stroke::new(1.0, style.broken);
            }
        }
        if accent {
            format.color = style.accent;
        }
        paint.append(&mut job, span.text, &format);
    };
    let mut fence = Fences::of(text);
    // Where the code of the open block starts, and its language.
    let mut code: Option<(usize, &'static syntax::Language)> = None;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        let start = end;
        end += line.len();
        let before = fence.open;
        if fenced_line(line, &mut fence) {
            if fence.open == before && code.is_some() {
                // Coloured with the rest of its block, once that is read.
                continue;
            }
            if let Some((from, language)) = code.take() {
                append(Part::Code(&text[from..start], language));
            }
            append(Part::Span(plain_span(line, Ink::Code), Block::Plain, false));
            if fence.open.is_some() && fence_depth(fence) == 0 {
                code = syntax::of_block(fence_info(line)).map(|l| (end, l));
            }
            continue;
        }
        let b = classify(line.trim_end_matches(['\r', '\n']));
        let para = paragraph_style(line);
        let kind = if matches!(para.kind, Block::Heading(_)) {
            para.kind
        } else {
            b.kind
        };
        let prefix = if matches!(para.kind, Block::Heading(_)) {
            para.indent + para.prefix
        } else {
            b.indent + b.prefix
        };
        if prefix > 0 {
            append(Part::Span(plain_span(&line[..prefix], Ink::Marker), b.kind, b.kind.list().is_some()));
        }
        inline(&line[prefix..], |span| append(Part::Span(span, kind, false)));
    }
    if let Some((from, language)) = code {
        append(Part::Code(&text[from..], language));
    }
    if text.is_empty() {
        job.append(
            "",
            0.0,
            style.format(Block::Plain, plain_span("", Ink::Body)),
        );
    }
    job
}

/// Byte ranges of the prose on the lines of `text` that touch byte range
/// `bytes`: the words a reader sees, without markup, code, link addresses,
/// links that show their own address or note name, or image descriptions.
/// Spell checking reads only these. Ranges side by side are joined, so a
/// word split by an unpaired `*` stays one.
pub(crate) fn prose(text: &str, bytes: Range<usize>) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut fence = Fences::of(text);
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        let start = end;
        end += line.len();
        // Every line before the shown ones still opens or closes code.
        let code = fenced_line(line, &mut fence);
        if start > bytes.end {
            break;
        }
        if end < bytes.start || code {
            continue;
        }
        let para = paragraph_style(line);
        let prefix = if matches!(para.kind, Block::Heading(_)) {
            para.indent + para.prefix
        } else {
            let b = classify(line.trim_end_matches(['\r', '\n']));
            b.indent + b.prefix
        };
        let mut add = |part: &str| {
            if !part.is_empty() {
                let at = part.as_ptr() as usize - text.as_ptr() as usize;
                match out.last_mut() {
                    Some(last) if last.end == at => last.end = at + part.len(),
                    _ => out.push(at..at + part.len()),
                }
            }
        };
        inline(&line[prefix..], |span| match span.ink {
            Ink::Body => add(span.text),
            // A link's own label (minus any code in it), not its address
            // or note name.
            Ink::Link(dest) if !std::ptr::eq(span.text, dest) => inline(span.text, |part| {
                if matches!(part.ink, Ink::Body) {
                    add(part.text);
                }
            }),
            _ => {}
        });
    }
    out
}

/// An image embed, `![alt](destination)`, outside code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImageRef {
    /// Byte range of the whole markup.
    pub markup: Range<usize>,
    /// Byte range of the alt text between the brackets.
    pub alt: Range<usize>,
    /// Byte range of everything between the parentheses.
    pub dest: Range<usize>,
    /// Line of the note it is on, from 0.
    pub line: usize,
}

/// Where a line's inline content starts, after any list, quote or heading
/// marker (the same split the editor highlights with).
fn content_start(line: &str) -> usize {
    let para = paragraph_style(line);
    if matches!(para.kind, Block::Heading(_)) {
        para.indent + para.prefix
    } else {
        let b = classify(line.trim_end_matches(['\r', '\n']));
        b.indent + b.prefix
    }
}

/// Every image embed in `text`, in order, by the same rules the editor uses
/// to style them: nothing inside code spans or fenced code counts.
pub(crate) fn images(text: &str) -> Vec<ImageRef> {
    let mut out = Vec::new();
    if !text.contains("![") {
        return out;
    }
    let mut fence = Fences::of(text);
    let mut offset = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += line.len();
        // The fence state must see every line, so check it first.
        if fenced_line(line, &mut fence) || !line.contains("![") {
            continue;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        let prefix = content_start(line).min(line.len());
        let mut at = start + prefix;
        inline(&line[prefix..], |span| {
            if let Ink::Image(dest) = span.ink {
                let alt = at..at + span.text.len();
                let dest = alt.end + 2..alt.end + 2 + dest.len();
                out.push(ImageRef { markup: alt.start - 2..dest.end + 1, alt, dest, line: index });
            }
            at += span.text.len();
        });
    }
    out
}

/// The line holds images and nothing else but whitespace.
pub(crate) fn only_images(line: &str) -> bool {
    let line = line.trim_end_matches(['\r', '\n']);
    if !line.contains("![") {
        return false;
    }
    let refs = images(line);
    if refs.is_empty() {
        return false;
    }
    let mut last = 0;
    for r in &refs {
        if !line[last..r.markup.start].trim().is_empty() {
            return false;
        }
        last = r.markup.end;
    }
    line[last..].trim().is_empty()
}

/// How a link is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LinkKind {
    /// `[[destination]]` or `[[destination|label]]` (also `![[…]]`).
    Wiki,
    /// `[label](destination)`.
    Markdown,
    /// An autolink (`<https://…>`) or a bare web address.
    Url,
}

/// A link found in note text: its destination as written and that
/// destination's byte range in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkSpan<'a> {
    pub dest: &'a str,
    pub range: Range<usize>,
    pub kind: LinkKind,
    /// The byte range of a wiki link's own label (`[[destination|label]]`).
    pub label: Option<Range<usize>>,
}

/// Every link in `text`, in order, by the same rules the editor and the
/// reading view use: nothing inside code blocks or code spans, and nothing
/// escaped with a backslash.
pub(crate) fn for_each_link<'a>(text: &'a str, mut found: impl FnMut(LinkSpan<'a>)) {
    let mut fence = Fences::of(text);
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if fenced_line(line, &mut fence) {
            continue;
        }
        let body = line.trim_end_matches(['\r', '\n']);
        inline(body, |span| {
            let Ink::Link(dest) = span.ink else { return };
            // Every destination is a slice of `body`.
            let at = dest.as_ptr() as usize - body.as_ptr() as usize;
            let kind = if body[..at].ends_with("[[") {
                LinkKind::Wiki
            } else if body[..at].ends_with("](") {
                LinkKind::Markdown
            } else {
                LinkKind::Url
            };
            let end = start + at + dest.len();
            let label = (kind == LinkKind::Wiki && span.text.as_ptr() != dest.as_ptr()).then(|| {
                let at = start + span.text.as_ptr() as usize - body.as_ptr() as usize;
                at..at + span.text.len()
            });
            found(LinkSpan { dest, range: start + at..end, kind, label });
        });
    }
}

/// The byte ranges of `text` that show as a link (what [`link_at`] finds
/// there), in one pass.
pub(crate) fn link_text_ranges(text: &str) -> Vec<Range<usize>> {
    let mut fence = Fences::of(text);
    let mut offset = 0;
    let mut out = Vec::new();
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if fenced_line(line, &mut fence) {
            continue;
        }
        let mut at = start;
        inline(line.trim_end_matches(['\r', '\n']), |s| {
            if matches!(s.ink, Ink::Link(_)) {
                out.push(at..at + s.text.len());
            }
            at += s.text.len();
        });
    }
    out
}

pub(crate) fn link_at(text: &str, cursor: usize) -> Option<String> {
    let pos = commands::byte_at(text, cursor);
    let start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    let line = text[start..].split('\n').next()?;
    if inside_code(&text[..start], line) {
        return None;
    }
    let mut target = None;
    let mut at = start;
    if fence_marker(line).is_some() {
        return None;
    }
    inline(line, |s| {
        if (at..at + s.text.len()).contains(&pos) {
            if let Ink::Link(url) = s.ink {
                target = Some(url.to_owned());
            }
        }
        at += s.text.len();
    });
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The prose spell checking reads, piece by piece.
    fn prose_of(text: &str) -> Vec<&str> {
        prose(text, 0..text.len()).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn an_equation_ends_in_the_quotes_it_started_in() {
        let fenced = |text: &str| {
            let mut state = Fences::of(text);
            text.lines().map(|l| fenced_line(l, &mut state)).collect::<Vec<_>>()
        };
        assert_eq!(fenced("$$\nx\n> $$\n- [ ] task"), [false; 4]);
        assert_eq!(fenced("$$\nx\n> $$\n$$\nend"), [true, true, true, true, false]);
        assert_eq!(fenced("> $$\n> x\n> $$\nend"), [true, true, true, false]);
    }

    #[test]
    fn every_equation_block_is_found_at_the_caret() {
        for text in ["~~~math\nx^2\n~~~", "``` math\nx^2\n```", "$$\nx^2\n$$"] {
            assert_eq!(equation_at(text, 10).map(|(_, tex)| tex.into_owned()).as_deref(), Some("x^2").filter(|_| text.len() > 10), "{text}");
        }
    }

    /// Dollar signs that end nothing take no longer the more there are.
    #[test]
    fn unmatched_dollar_signs_are_read_in_one_go() {
        for piece in ["$$\\$ ", "$$ ", "$x ", "$$$ ", "$$a\\$$ ", "`$$` $$x$ ", "\\$$$\\"] {
            let text = piece.repeat(1_000_000 / piece.len());
            let start = std::time::Instant::now();
            let mut spans = 0;
            inline(&text, |_| spans += 1);
            assert!(start.elapsed().as_secs() < 5, "{piece}: {:?}", start.elapsed());
        }
    }

    #[test]
    fn prose_leaves_out_markup_code_and_addresses() {
        assert_eq!(prose_of("# Title here\n"), ["Title here\n"]);
        assert_eq!(prose_of("- item **bold** `code` end"), ["item ", "bold", " ", " end"]);
        // A link's label is prose; its address, a bare address and a link
        // that shows its note's name are not.
        assert_eq!(prose_of("see [the docs](https://x.org) or https://y.org"), ["see ", "the docs", " or "]);
        assert_eq!(prose_of("[[Meeting notes]] and [[Plan|the plan]]"), [" and ", "the plan"]);
        assert_eq!(prose_of("![a picture](p.png) after"), [" after"]);
        // Code inside a link's label isn't.
        assert_eq!(prose_of("[see `some wrd code` here](https://x.org)"), ["see ", " here"]);
        // Fenced code is never prose.
        assert_eq!(prose_of("before\n```\nlet x\n```\nafter"), ["before\n", "after"]);
        // A word split by an unpaired mark stays one piece.
        assert_eq!(prose_of("snake*case"), ["snake*case"]);
    }

    #[test]
    fn prose_reads_only_the_lines_asked_for_but_follows_fences_from_the_top() {
        let text = "one\n```\ncode\n```\nfive\nsix\n";
        // "code" sits in a fence that opened above the lines asked for.
        let code = text.find("code").unwrap();
        assert!(prose(text, code..code + 2).is_empty());
        let five = text.find("five").unwrap();
        assert_eq!(prose(text, five..five + 1).iter().map(|r| &text[r.clone()]).collect::<Vec<_>>(), ["five\n"]);
    }

    fn text_style() -> Style {
        Style {
            size: 16.0,
            zoom: 1.0,
            text: Color32::BLACK,
            weak: Color32::GRAY,
            accent: Color32::BLUE,
            link: Color32::LIGHT_BLUE,
            broken: Color32::RED,
            code_bg: Color32::LIGHT_GRAY,
            highlight: Color32::YELLOW,
            find: Color32::GOLD,
            lists: Default::default(),
            columns: true,
            code: code::Look::plain(16.0),
        }
    }

    fn visible(s: &str) -> String {
        visible_inline(s)
    }

    #[test]
    fn link_text_ranges_agree_with_link_at() {
        let text = "Ä [[Plan|today]] and [the doc](Notes.md) `[[x]]`\r\n<https://a.b> [[Été]] \\[[no]]\n```\n[[in code]]\n```\n> [[Quoted|q]] ok";
        let ranges = link_text_ranges(text);
        for (i, (at, _)) in text.char_indices().enumerate() {
            let inside = ranges.iter().any(|r| r.contains(&at));
            assert_eq!(inside, link_at(text, i).is_some(), "char {i} at byte {at}: {:?}", &text[at..]);
        }
        assert!(!ranges.is_empty());
    }

    #[test]
    fn styled_source_preserves_unicode_offsets_and_crlf() {
        let text = "# Tête ###\r\n\r\n> Ä **élève** et [[α|β]]\r\n- [x] ✅\n\n```rs\n*x*\n```";
        let style = text_style();
        let active = highlight("phi phi", style, &[0..3, 4..7], Some(1));
        assert_eq!(active.sections[0].format.underline, Stroke::NONE);
        assert_ne!(
            active.sections.last().unwrap().format.underline,
            Stroke::NONE
        );
        let job = highlight(text, style, &matches(text, "ÉLÈVE"), None);
        assert_eq!(job.text, text);
        let hit: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == style.find)
            .map(|s| &text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(hit, "élève");
        let stale: Vec<_> = [(1, 4), (20, 30)].into_iter().map(|(a, b)| a..b).collect();
        assert_eq!(highlight("é", style, &stale, None).text, "é");
        assert_eq!(
            visible(r#"**strong *and italic*** \*literal\* `a*b`"#),
            "strong and italic *literal* a*b"
        );
        assert_eq!(visible("``a`b`` unmatched `"), "a`b unmatched `");
    }

    #[test]
    fn links_that_lead_nowhere_are_red() {
        let style = text_style();
        let text = "[[Here]] and [[Gone|label]] and [x](gone.md) `[[Gone]]`";
        let job = highlight_with(text, style, &[], None, &|dest| dest.starts_with("Gone") || dest == "gone.md");
        let red: Vec<&str> = job
            .sections
            .iter()
            .filter(|s| s.format.color == style.broken)
            .map(|s| &text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        // The visible text of each link that leads nowhere turns red.
        assert_eq!(red, ["label", "x"]);
        let mut found = Vec::new();
        for_each_link(text, |l| found.push((l.dest, l.kind, &text[l.range])));
        assert_eq!(found.iter().filter(|f| f.0 == f.2).count(), found.len());
        assert_eq!(found.iter().map(|f| f.1).collect::<Vec<_>>(), [LinkKind::Wiki, LinkKind::Wiki, LinkKind::Markdown]);
    }

    #[test]
    fn outline_uses_source_character_indices_and_ignores_code() {
        let text = "# Class ##\r\nè🎓\n ````rust\n# internal\n```\n~~~\n````\n###\tC#\n    # indented\n\t# code\n#\n# #\n~~~\n# hidden";
        let expected = text[..text.find("###\tC#").unwrap()].chars().count();
        assert_eq!(
            outline(text),
            vec![(1, "Class".to_owned(), 0), (3, "C#".to_owned(), expected)]
        );
        assert_eq!(outline("~~~\n# ignored\n~~~~\n# Résumé")[0].1, "Résumé");
    }

    #[test]
    fn find_returns_complete_original_characters() {
        let text = "İstanbul 이 éÉ 東京";
        assert_eq!(
            &text[matches(text, "i\u{307}stanbul")[0].clone()],
            "İstanbul"
        );
        assert!(matches(text, "i").is_empty());
        let result: Vec<_> = matches(text, "é").into_iter().map(|r| &text[r]).collect();
        assert_eq!(result, ["é", "É"]);
        assert!(matches(text, "").is_empty());
        let greek = "ΟΣ ος οσ";
        assert_eq!(matches(greek, "ΟΣ").len(), 3);
        assert_eq!(matches(greek, "ος"), matches(greek, "ΟΣ"));
    }

    #[test]
    fn links_with_aliases_and_parentheses_use_original_positions() {
        let s = "🧪 [[Week 1#Atoms|lecture]] and [notes](https://a.test/Magnetite_(mineral)), (https://a.test/(x)).";
        for (label, target) in [
            ("lecture", "Week 1#Atoms"),
            ("notes", "https://a.test/Magnetite_(mineral)"),
            ("https://a.test/(x)", "https://a.test/(x)"),
        ] {
            let i = s[..s.find(label).unwrap()].chars().count();
            assert_eq!(link_at(s, i).as_deref(), Some(target));
        }
        assert_eq!(visible("[[Week 1#Atoms|lecture]]"), "lecture");
        assert!(link_at("```md\n[notes](x)\n```", 8).is_none());
        assert!(link_at("`[x](y)`", 2).is_none());
    }

    #[test]
    fn fences_inside_block_quotes_keep_their_contents_literal() {
        let text = "> ```\n> # Example\n> ```\n> # Quoted heading\nafter\n";
        let titles: Vec<String> = outline(text).into_iter().map(|h| h.1).collect();
        assert_eq!(titles, ["Quoted heading"]);
        // The fence ends with the quote even without a closing fence.
        let open = "> ```\n> code\n# Real\n";
        assert_eq!(outline(open).into_iter().map(|h| h.1).collect::<Vec<_>>(), ["Real"]);
        // The first line after the quote is ordinary text again.
        let after = "> ```\n> [[Inside]]\n[[Outside]]\n";
        assert_eq!(link_at(after, after.find("Outside").unwrap()).as_deref(), Some("Outside"));
        assert_eq!(link_at(after, after.find("Inside").unwrap()), None);
    }

    #[test]
    fn a_fence_may_be_as_far_in_as_its_list_item() {
        let titles = |text: &str| outline(text).into_iter().map(|h| h.1).collect::<Vec<_>>();
        for ws in ["  ", "    ", "\t", "\t  "] {
            let text = format!("- a\n  1. b\n\n{ws}```\n# code\n{ws}```\n# Real\n");
            assert_eq!(titles(&text), ["Real"], "{ws:?}");
            assert_eq!(titles(&text.replace("```", "> ```").replace("# code", "> # code")), ["Real"]);
        }
        // Code that starts beside an item's marker isn't read as code, and
        // what ends it starts none.
        for text in ["1. ```sh\n   x\n\n   ```\n# Real", "- a\n    - [ ] ```\n      x\n      ```\n# Real", "- ```\n```\n# code\n```\n# Real", "- ```\n  ```js\n  ```\n# Real", "- ~~~\n  ```\n  ~~~\n# Real"] {
            assert_eq!(titles(text), ["Real"], "{text}");
        }
        // A fence shown in a code block doesn't end it.
        assert_eq!(titles("```\n    ```\n# code\n```\n# Real\n"), ["Real"]);
        assert_eq!(titles("- a\n  - b\n    ```\n        ```\n# code\n  ```\n# Real\n"), ["Real"]);
    }

    #[test]
    fn a_line_of_code_reads_without_the_indentation_of_its_list_item() {
        assert_eq!(code_line("    a", 0, 2), "  a");
        assert_eq!(code_line(" a", 0, 4), "a");
        assert_eq!(code_line("\t\ta", 0, 4), "\ta");
        // Half a tab can't be taken off.
        assert_eq!(code_line("\ta", 0, 2), "\ta");
        assert_eq!(code_line("  > >     é  ", 2, 2), "  é  ");
        assert_eq!(code_line("  ", 0, 4), "");
        assert_eq!(code_line("a", 0, 0), "a");
    }

    #[test]
    fn the_code_block_at_a_place_is_found_with_its_language() {
        let text = "a\n```py x\nb\n```\nc\n> ~~~ {.rust}\n> d\nnot quoted\n````\n```\nopen";
        let at = |s: &str| code_at(text, text.find(s).unwrap()).map(|(info, c)| (info, &text[c.at], c.quotes));
        assert_eq!(at("a\n"), None);
        assert_eq!(at("```py"), None);
        assert_eq!(at("b\n"), Some(("py x", "b\n", 0)));
        assert_eq!(at("```\nc"), Some(("py x", "b\n", 0)));
        assert_eq!(at("c\n"), None);
        assert_eq!(at("> d"), Some(("{.rust}", "> d\n", 1)));
        assert_eq!(at("not quoted"), None);
        // Shorter fences are code, and an open block goes on to the end.
        assert_eq!(at("open"), Some(("", "```\nopen", 0)));
        assert_eq!(code_at(text, text.len()).map(|(_, c)| c.at.end), Some(text.len()));
        // A block with no code yet, between its fences and right after one.
        assert_eq!(code_at("```\n```", 4).map(|(_, c)| c.at), Some(4..4));
        assert_eq!(code_at("```\n", 4).map(|(_, c)| c.at), Some(4..4));
        assert_eq!(code_at("```", 3), None);
    }

    #[test]
    fn angle_links_stop_at_a_nested_bracket() {
        assert_eq!(link_at("<https://example.test>", 3).as_deref(), Some("https://example.test"));
        let many = "<https://example.test ".repeat(200) + ">";
        assert_eq!(link_at(&many, 3).as_deref(), Some("https://example.test"));
    }

    #[test]
    fn a_style_around_a_web_address_ends_after_it() {
        for (s, target) in [
            ("**https://a.test/b.**", "https://a.test/b"),
            ("_a ***https://a.test/b***_", "https://a.test/b"),
            ("==https://a.test/?q=b==, c", "https://a.test/?q=b"),
            ("a* https://a.test/*, **b**", "https://a.test/*"),
            ("*see https://a.test/**", "https://a.test/*"),
            ("==https://a.test/?q=YWI====", "https://a.test/?q=YWI=="),
        ] {
            assert_eq!(link_at(s, s.find("http").unwrap()).as_deref(), Some(target));
        }
        assert_eq!(visible("_a ***https://a.test/b***_"), "a https://a.test/b");
    }

    #[test]
    fn images_are_found_outside_code_with_exact_ranges() {
        let text = "# Lab\n- ![Cell **wall**](<a b.png>) and ![](c.png)\n`![no](x.png)`\n```\n![no](y.png)\n```\n> ![é](d%20e.png \"T\")\r\n";
        let refs = images(text);
        let found: Vec<(&str, &str, usize)> = refs.iter().map(|r| (&text[r.alt.clone()], &text[r.dest.clone()], r.line)).collect();
        assert_eq!(
            found,
            [("Cell **wall**", "<a b.png>", 1), ("", "c.png", 1), ("é", "d%20e.png \"T\"", 6)]
        );
        for r in &refs {
            assert!(text[r.markup.clone()].starts_with("!["));
            assert!(text[r.markup.clone()].ends_with(')'));
        }
        assert!(images("no images here").is_empty());
        assert!(only_images("  ![a](a.png) ![b](b.png) \n"));
        assert!(!only_images("see ![a](a.png)"));
        assert!(!only_images("`![a](a.png)`"));
        // The alt text is styled like code and is never a clickable link.
        assert_eq!(link_at("![a](a.png)", 2), None);
    }

    #[test]
    fn a_wiki_link_with_its_separator_escaped_for_a_table_leads_to_the_note() {
        let cell = "| [[Notes.md\\|Week 1]] |";
        assert_eq!(link_at(cell, cell.find("Week").unwrap()).as_deref(), Some("Notes.md"));
        assert_eq!(visible(cell), "| Week 1 |");
        let plain = "[[Notes.md|Week 1]]";
        assert_eq!(link_at(plain, plain.find("Week").unwrap()).as_deref(), Some("Notes.md"));
    }

    #[test]
    fn large_malformed_bracket_sequences_remain_plain_text() {
        let text = "[".repeat(32_000);
        assert_eq!(visible(&text), text);
    }

    #[test]
    fn comparisons_and_lines_of_equals_signs_are_no_highlights() {
        let reads = |s: &str, want: &str| {
            assert_eq!(visible_inline(s), want, "{s}");
            set_highlighting(false);
            assert_eq!(visible_inline(s), s, "off, {s}");
            set_highlighting(true);
        };
        for same in [
            "=", "==", "===", "====", "=====", "==== Title ====", "x ==== y", "a == b, c == d", "a === b", "a===b && c===d", "a==b",
            "if a==b and c==d or e==f", "f(x)==g(y) and h[0]==(1 + 2)", "== a ==", "==a", "a ===", "x == y, z==w",
        ] {
            reads(same, same);
        }
        for (src, want) in [
            ("==a==", "a"), ("un==believ==able", "unbelievable"), ("a==b and ==c d== e", "a==b and c d e"),
            ("if a==b and c==d, ==see this==", "if a==b and c==d, see this"), ("(==two words==)", "(two words)"),
            ("==a b==c", "a bc"), ("fo==o, b==ar", "foo, bar"), ("x==a, b==y", "xa, by"), ("a==b c==", "ab c"), ("x==a b==y", "xa by"), ("===b==", "=b"), ("==x===", "x="), ("a ===b==", "a =b"), ("E===mc2==", "E=mc2"), ("(==one, two==)", "(one, two)"), ("[==a; b==]", "[a; b]"),
            ("f(==salt and pepper==)", "f(salt and pepper)"),
        ] {
            reads(src, want);
        }
    }
}

//! The model behind formatted editing.
//!
//! A note is read into blocks: lines of text, tables, code, images and
//! dividers. Each editable part of a block (a line's contents, a table cell,
//! a code block's body) is a *field* with visible text and styles, and every
//! visible character remembers the Markdown bytes it came from.
//!
//! The Markdown stays the only copy of the note. An edit first tries the
//! smallest change to the user's own source; each candidate is parsed back
//! and kept only when it shows exactly what the editor expects. Otherwise the
//! field is written out again from its visible text and styles. Typed
//! characters are never dropped: if nothing matches, the plain splice wins.
use super::{
    classify, fence_depth, fenced_line, inline,
    lists::{self, Nesting},
    reading::{column_aligns, decode_pipes, escaped_at, separator_row, table_cells},
    Block, Face, Fences, Ink, List, Style,
};
use crate::notes::images::links::{apply, Edit};
use crate::notes::lines;
use crate::notes::math::{dollars, PLACE};
use eframe::egui::{Align, TextFormat};
use std::{borrow::Cow, collections::HashSet, ops::Range, rc::Rc};

pub(crate) mod insert;
pub(crate) mod look;
mod span;
mod typed;
pub(crate) use span::{copy_span, delete_span, on_fields, joining, paste_items, with_number, Span, Spot};
pub(crate) use typed::Typed;

pub(crate) const BOLD: u8 = 1;
pub(crate) const ITALIC: u8 = 1 << 1;
pub(crate) const STRIKE: u8 = 1 << 2;
pub(crate) const MARK: u8 = 1 << 3;
pub(crate) const CODE: u8 = 1 << 4;
const EMPHASIS: u8 = BOLD | ITALIC | STRIKE | MARK;
pub(crate) const ALL_MARKS: [u8; 5] = [BOLD, ITALIC, STRIKE, MARK, CODE];

// ---------------------------------------------------------------------------
// Visible text and styles
// ---------------------------------------------------------------------------

/// What a run of visible text links to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Link {
    /// `[label](destination)`.
    Url(String),
    /// `<https://…>`: the address is the text.
    Auto,
    /// A web address written as plain text.
    Bare,
    /// `[[target]]` (`None`: the text is the target) or `[[target|label]]`.
    Wiki(Option<String>),
    /// `![description](destination)`.
    Image(String),
}

impl Link {
    /// What following the link opens, given its visible text.
    pub(crate) fn target<'a>(&'a self, text: &'a str) -> &'a str {
        match self {
            Link::Url(d) | Link::Image(d) => d,
            Link::Wiki(Some(t)) => t,
            Link::Auto | Link::Bare | Link::Wiki(None) => text,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Attr {
    pub marks: u8,
    pub link: Option<Rc<Link>>,
    /// Which link the character belongs to: where that link starts in the
    /// field's Markdown, or [`NEW_LINK`] for one being made. Two links side
    /// by side (`[[Alpha]][[Beta]]`) stay two even when they read alike.
    pub link_at: u32,
    /// The equation that the character, a [`PLACE`], stands for.
    pub math: Option<Rc<Math>>,
}

/// An equation in a line of text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Math {
    pub tex: String,
    /// Written `$$…$$`.
    pub display: bool,
}

impl Math {
    fn same(&self, other: &Math) -> bool {
        self.display == other.display && dollars::core(self.tex.trim()) == dollars::core(other.tex.trim())
    }
}

/// [`Attr::link_at`] of a link the editor is making.
pub(crate) const NEW_LINK: u32 = u32::MAX;

impl Attr {
    /// Turn styles on or off. A web address in code is no link.
    fn set(&mut self, marks: u8, on: bool) {
        self.marks = if on { self.marks | marks } else { self.marks & !marks };
        if self.math.is_some() {
            self.marks &= !CODE;
        }
        if on && marks & CODE != 0 && self.link.as_deref() == Some(&Link::Bare) {
            self.link = None;
            self.link_at = 0;
        }
    }

    pub(crate) fn has(&self, mark: u8) -> bool {
        self.marks & mark != 0
    }

    /// Styled `marks` and part of a new link.
    pub(crate) fn new_link(marks: u8, link: Link) -> Attr {
        Attr { marks, link: Some(Rc::new(link)), link_at: NEW_LINK, math: None }
    }

    /// Styled `marks`, and still the equation it may be.
    fn only(&self, marks: u8) -> Attr {
        Attr { marks, math: self.math.clone(), ..Attr::default() }
    }

    pub(crate) fn equation(tex: &str, display: bool) -> Attr {
        Attr { math: Some(Rc::new(Math { tex: tex.to_owned(), display })), ..Attr::default() }
    }

    fn same_math(&self, other: &Attr) -> bool {
        match (&self.math, &other.math) {
            (Some(a), Some(b)) => a.same(b),
            (a, b) => a.is_none() && b.is_none()
        }
    }

    /// Whether both characters belong to one link.
    pub(crate) fn same_link(&self, other: &Attr) -> bool {
        self.link.is_some() && self.link == other.link && self.link_at == other.link_at
    }

    /// What must match for two characters to look the same. Emphasis on a
    /// space can't always be written (`**bold **` doesn't close), and a bare
    /// web address follows from its text.
    fn key(&self, c: char) -> (u8, Option<&Link>) {
        let marks = if c.is_whitespace() { self.marks & CODE } else { self.marks };
        (marks, self.link.as_deref().filter(|l| **l != Link::Bare))
    }
}

/// Visible text with one set of styles per character.
#[derive(Clone, Debug, Default)]
pub(crate) struct Content {
    pub text: String,
    pub attr: Vec<Attr>,
}

impl Content {
    #[cfg(test)]
    pub(crate) fn plain(text: &str) -> Self {
        Self { text: text.to_owned(), attr: vec![Attr::default(); text.chars().count()] }
    }

    pub(crate) fn len(&self) -> usize {
        self.attr.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.attr.is_empty()
    }

    /// Byte offset of character `i` in `text`.
    pub(crate) fn byte(&self, i: usize) -> usize {
        byte_of(&self.text, i)
    }

    pub(crate) fn splice(&mut self, r: Range<usize>, s: &str, attr: &Attr) {
        let r = r.start.min(self.len())..r.end.min(self.len());
        let bytes = self.byte(r.start)..self.byte(r.end);
        self.text.replace_range(bytes, s);
        self.attr.splice(r, std::iter::repeat_n(attr.clone(), s.chars().count()));
    }

    pub(crate) fn slice(&self, r: Range<usize>) -> Content {
        let r = r.start.min(self.len())..r.end.min(self.len());
        Content { text: self.text[self.byte(r.start)..self.byte(r.end)].to_owned(), attr: self.attr[r].to_vec() }
    }

    pub(crate) fn append(&mut self, other: &Content) {
        self.text.push_str(&other.text);
        self.attr.extend_from_slice(&other.attr);
    }

    /// The styles text typed at boundary `i` takes: those of the character
    /// before it. Links and code continue only inside themselves, so typing
    /// at either edge of a link or code span writes ordinary text.
    pub(crate) fn inherit(&self, i: usize) -> Attr {
        let n = self.len();
        if n == 0 {
            return Attr::default();
        }
        let base = if i > 0 { &self.attr[i - 1] } else { &self.attr[0] };
        let mut attr = Attr { marks: base.marks & EMPHASIS, ..Attr::default() };
        if i > 0 && i < n {
            let (l, r) = (&self.attr[i - 1], &self.attr[i]);
            if l.marks & r.marks & CODE != 0 {
                attr.marks |= CODE;
            }
            if l.same_link(r) {
                attr.link.clone_from(&l.link);
                attr.link_at = l.link_at;
            }
        }
        attr
    }

    /// Whether every visible (non-space) character in `r` has `mark`.
    pub(crate) fn all_have(&self, r: Range<usize>, mark: u8) -> bool {
        let mut any = false;
        for (c, a) in self.text.chars().zip(&self.attr).skip(r.start).take(r.len()) {
            if !c.is_whitespace() {
                any = true;
                if !a.has(mark) {
                    return false;
                }
            }
        }
        any
    }

    /// The form Markdown can express: a link label has one style, and no
    /// code inside it.
    pub(crate) fn normalized(mut self) -> Content {
        let mut i = 0;
        while i < self.attr.len() {
            if self.attr[i].link.is_none() {
                i += 1;
                continue;
            }
            let first = self.attr[i].clone();
            let marks = first.marks & EMPHASIS;
            while i < self.attr.len() && self.attr[i].same_link(&first) {
                self.attr[i].marks = marks;
                i += 1;
            }
        }
        self
    }

    /// Looks the same as `other`.
    pub(crate) fn same(&self, other: &Content) -> bool {
        self.text == other.text
            && self.attr.len() == other.attr.len()
            && self.text.chars().zip(self.attr.iter().zip(&other.attr)).all(|(c, (a, b))| a.key(c) == b.key(c) && a.same_math(b))
    }

    /// The text as it reads elsewhere, with the source of its equations.
    pub(crate) fn copied(&self) -> String {
        if self.attr.iter().all(|a| a.math.is_none()) {
            return self.text.clone();
        }
        let mut out = String::with_capacity(self.text.len() + 16);
        for (c, a) in self.text.chars().zip(&self.attr) {
            match &a.math {
                Some(m) => out.extend([if m.display { "$$" } else { "$" }, &m.tex, if m.display { "$$" } else { "$" }]),
                None => out.push(c),
            }
        }
        out
    }

    /// Whether any character has a style or link.
    pub(crate) fn styled(&self) -> bool {
        self.attr.iter().any(|a| a.marks != 0 || a.link.is_some() || a.math.is_some())
    }
}

pub(crate) fn byte_of(text: &str, i: usize) -> usize {
    text.char_indices().nth(i).map_or(text.len(), |(b, _)| b)
}

/// A field's visible content and where each character came from.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rich {
    pub content: Content,
    /// Source byte range of each visible character, relative to the field.
    pub src: Vec<Range<usize>>,
    /// Source byte ranges of hidden markup, in order.
    hidden: Vec<Range<usize>>,
    /// Links and pictures without text, which show nothing: the visible
    /// position and Markdown of each.
    empty: Vec<(usize, String)>,
    /// Length of the field's source.
    len: usize,
}

/// The links and pictures without text a field may have, which its
/// [`Content`] doesn't show.
#[derive(Default)]
struct Empties {
    /// Where they go, and their Markdown.
    kept: Vec<(usize, String)>,
    /// How many there may be when `kept` has none because the text had no
    /// room for them.
    lost: usize,
}

impl Empties {
    /// These and no others.
    fn just(kept: Vec<(usize, String)>) -> Self {
        Empties { kept, lost: 0 }
    }

    /// Whether a way of writing the field that reads as `rich` will do.
    fn fit(&self, rich: &Rich) -> bool {
        let same = || self.kept.iter().map(|(_, src)| src).eq(rich.empty.iter().map(|(_, src)| src));
        if self.lost > 0 { rich.empty.len() <= self.lost } else { same() }
    }

    /// For when the text has no room for them, as inside a web address.
    fn gone(&self) -> Option<Self> {
        (!self.kept.is_empty()).then(|| Empties { kept: Vec::new(), lost: self.kept.len() })
    }
}

impl Rich {
    /// A field whose text is its own source (code).
    pub(crate) fn literal(s: &str) -> Self {
        let mut r = Rich { len: s.len(), ..Default::default() };
        for (i, c) in s.char_indices() {
            r.push(c, i..i + c.len_utf8(), Attr::default());
        }
        r
    }

    fn push(&mut self, c: char, src: Range<usize>, attr: Attr) {
        self.content.text.push(c);
        self.content.attr.push(attr);
        self.src.push(src);
    }

    pub(crate) fn len(&self) -> usize {
        self.src.len()
    }

    /// Source offsets where text inserted at visible boundary `i` may go,
    /// from just after the previous character to just before the next one.
    fn gap(&self, i: usize) -> Vec<usize> {
        let i = i.min(self.len());
        let lo = if i == 0 { 0 } else { self.src[i - 1].end };
        let hi = if i == self.len() { self.len } else { self.src[i].start };
        let mut points = vec![lo];
        points.extend(self.hidden.iter().filter(|h| h.start >= lo && h.end <= hi).map(|h| h.end));
        points.push(hi);
        points.dedup();
        points
    }

    /// Source byte span of visible characters `r` (`r` non-empty).
    fn span(&self, r: &Range<usize>) -> Range<usize> {
        self.src[r.start].start..self.src[r.end - 1].end
    }

    /// The links and pictures without text among visible characters `part`,
    /// for a line with those after `before` others.
    fn empties_in(&self, part: Range<usize>, before: usize) -> Vec<(usize, String)> {
        let within = self.empty.iter().filter(|(at, _)| part.contains(at));
        within.map(|(at, src)| (before + at - part.start, src.clone())).collect()
    }

    /// The links and pictures without text once `new` other characters take
    /// the place of visible characters `out`. Those inside `out` go too.
    fn empties(&self, out: &Range<usize>, new: usize) -> Empties {
        let left = self.empty.iter().filter_map(|(at, src)| {
            let at = if *at <= out.start { *at } else { at.checked_sub(out.end)? + out.start + new };
            Some((at, src.clone()))
        });
        Empties::just(left.collect())
    }

    /// The source byte offset for caret position `i`.
    pub(crate) fn source_at(&self, i: usize) -> usize {
        if i == 0 {
            0
        } else {
            self.src.get(i - 1).map_or(self.len, |r| r.end)
        }
    }

    /// The caret position for source byte offset `at`.
    pub(crate) fn visible_at(&self, at: usize) -> usize {
        self.src.partition_point(|r| r.end <= at)
    }

    /// Hidden markup right before `at` / right after `at`.
    fn hidden_ending_at(&self, at: usize) -> Option<usize> {
        let mut start = None;
        let mut pos = at;
        while let Some(h) = self.hidden.iter().rev().find(|h| h.end == pos && h.start < pos) {
            start = Some(h.start);
            pos = h.start;
        }
        start
    }

    fn hidden_starting_at(&self, at: usize) -> Option<usize> {
        let mut end = None;
        let mut pos = at;
        while let Some(h) = self.hidden.iter().find(|h| h.start == pos && h.end > pos) {
            end = Some(h.end);
            pos = h.end;
        }
        end
    }
}

/// Read one field of inline Markdown, using the same rules as reading view.
pub(crate) fn parse_inline(s: &str) -> Rich {
    let base = s.as_ptr() as usize;
    let mut r = Rich { len: s.len(), ..Default::default() };
    let mut last_marker: Option<Range<usize>> = None;
    let mut image: Option<usize> = None;
    let mut in_math = false;
    inline(s, |span| {
        let at = span.text.as_ptr() as usize - base;
        let end = at + span.text.len();
        let before = last_marker.as_ref().filter(|m| m.end == at).map(|m| &s[m.clone()]);
        let f = span.face;
        let mark = |on: bool, bit: u8| if on { bit } else { 0 };
        let marks = mark(f.bold, BOLD)
            | mark(f.italic, ITALIC)
            | mark(f.strike, STRIKE)
            | mark(f.highlight, MARK)
            | mark(f.code, CODE);
        match span.ink {
            Ink::Marker if std::mem::take(&mut in_math) => {}
            Ink::Marker => {
                if let Some(first) = image.take() {
                    if let Some(dest) = span.text.strip_prefix("](").and_then(|t| t.strip_suffix(')')) {
                        let link = Some(Rc::new(Link::Image(dest.to_owned())));
                        if first == r.content.len() {
                            r.empty.push((first, s[at - "![".len()..end].to_owned()));
                        }
                        for a in &mut r.content.attr[first..] {
                            a.link.clone_from(&link);
                            a.link_at = u32::try_from(at).unwrap_or(NEW_LINK - 1);
                            a.marks &= !CODE;
                        }
                    }
                }
                r.hidden.push(at..end);
                last_marker = Some(at..end);
                return;
            }
            Ink::Link(dest) => {
                let kind = match before {
                    Some("[[") => Link::Wiki(None),
                    Some(m) if m.ends_with('|') => Link::Wiki(Some(dest.to_owned())),
                    Some("[") => Link::Url(dest.to_owned()),
                    Some("<") => Link::Auto,
                    _ => Link::Bare,
                };
                if span.text.is_empty() {
                    let (open, close) = match (&kind, before) {
                        (Link::Url(dest), _) => (1, "](".len() + dest.len() + 1),
                        (Link::Wiki(Some(_)), Some(target)) => ("[[".len() + target.len(), "]]".len()),
                        _ => ("[[".len(), "]]".len()),
                    };
                    r.empty.push((r.content.len(), s[at - open..at + close].to_owned()));
                }
                let attr = Attr { marks: marks & !CODE, link: Some(Rc::new(kind)), link_at: u32::try_from(at).unwrap_or(NEW_LINK - 1), math: None };
                // A label keeps its backslash escapes in the source.
                let mut chars = span.text.char_indices().peekable();
                while let Some((i, c)) = chars.next() {
                    if c == '\\' {
                        if let Some(&(j, next)) = chars.peek().filter(|(_, n)| n.is_ascii_punctuation()) {
                            chars.next();
                            r.push(next, at + i..at + j + next.len_utf8(), attr.clone());
                            continue;
                        }
                    }
                    r.push(c, at + i..at + i + c.len_utf8(), attr.clone());
                }
            }
            Ink::Math(display) => {
                // One character, whose source is the whole equation.
                let marks_len = 1 + usize::from(display);
                r.hidden.pop();
                r.push(PLACE, at - marks_len..end + marks_len, Attr { marks, ..Attr::equation(span.text, display) });
                last_marker = None;
                in_math = true;
                return;
            }
            Ink::Code | Ink::Body | Ink::Image(_) => {
                if matches!(span.ink, Ink::Image(_)) {
                    image = Some(r.content.len());
                }
                let mut start = at;
                if span.ink == Ink::Body && before == Some("\\") {
                    // The escaped character owns its backslash.
                    r.hidden.pop();
                    start = at - 1;
                }
                let attr = Attr { marks, ..Attr::default() };
                for (i, c) in span.text.char_indices() {
                    let from = if i == 0 { start } else { at + i };
                    r.push(c, from..at + i + c.len_utf8(), attr.clone());
                }
            }
        }
        last_marker = None;
    });
    r
}

impl Style {
    /// The text format for a character with `attr` in a block of `kind`.
    pub(crate) fn rich_format(&self, kind: Block, attr: &Attr) -> TextFormat {
        let image = matches!(attr.link.as_deref(), Some(Link::Image(_)));
        let face = Face {
            bold: attr.has(BOLD),
            italic: attr.has(ITALIC),
            strike: attr.has(STRIKE),
            highlight: attr.has(MARK),
            code: attr.has(CODE) || image,
        };
        let ink = if image || attr.has(CODE) {
            Ink::Code
        } else if attr.link.is_some() {
            Ink::Link("")
        } else {
            Ink::Body
        };
        self.format(kind, super::Span { text: "", ink, face })
    }
}

// ---------------------------------------------------------------------------
// Writing Markdown
// ---------------------------------------------------------------------------

/// Escape characters that would otherwise start Markdown.
pub(crate) fn escape_text(s: &str) -> String {
    let highlighting = super::highlighting();
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        let next = chars.get(i + 1).copied();
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let escape = match c {
            '\\' | '*' | '_' | '`' | '[' | ']' => true,
            '$' => dollars::enabled(),
            '=' if !highlighting => false,
            '~' | '=' => next == Some(c) || prev == Some(c),
            '<' => chars[i + 1..].starts_with(&['h', 't', 't', 'p']),
            _ => false,
        };
        if escape {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Whether what comes after `c` is read as part of a web address before it
/// (`address`: `c` was).
fn in_address(c: char, address: bool) -> bool {
    address && !super::ends_url(c)
}

/// One unit of output: a character, a code span or a link.
enum Atom {
    Char(usize),
    Code(Range<usize>),
    Link(Range<usize>),
    /// An equation.
    Math(usize),
}

/// Markdown that reads back as `c`: emphasis nests properly and opens and
/// closes next to visible characters, as the reading rules require.
pub(crate) fn markdown(c: &Content) -> String {
    markdown_with(c, &[])
}

/// [`markdown`] with `more`, Markdown that shows nothing, at these positions
/// in order.
fn markdown_with(c: &Content, more: &[(usize, String)]) -> String {
    write_markdown(&addresses_linked(c, more), more)
}

/// [`markdown_with`] as `c` has it: a web address that is text stays text
/// only with a backslash among `more`.
fn write_markdown(c: &Content, more: &[(usize, String)]) -> String {
    let highlighting = super::highlighting();
    let chars: Vec<char> = c.text.chars().collect();
    let n = chars.len();
    let mut atoms = Vec::new();
    let mut i = 0;
    while i < n {
        let a = &c.attr[i];
        let mut j = i + 1;
        if a.math.is_some() {
            atoms.push(Atom::Math(i));
        } else if a.link.is_some() {
            while j < n && c.attr[j].same_link(a) {
                j += 1;
            }
            atoms.push(Atom::Link(i..j));
        } else if a.has(CODE) {
            while j < n && c.attr[j].link.is_none() && c.attr[j].math.is_none() && c.attr[j].marks == a.marks {
                j += 1;
            }
            atoms.push(Atom::Code(i..j));
        } else {
            atoms.push(Atom::Char(i));
        }
        i = j;
    }
    // Emphasis per atom; a space takes only what continues on both sides.
    let first = |atom: &Atom| match atom {
        Atom::Char(i) | Atom::Math(i) => *i,
        Atom::Code(r) | Atom::Link(r) => r.start,
    };
    let is_space = |atom: &Atom| matches!(atom, Atom::Char(i) if chars[*i].is_whitespace());
    let own: Vec<u8> = atoms.iter().map(|a| c.attr[first(a)].marks & EMPHASIS).collect();
    let mut emphasis = own.clone();
    let mut k = 0;
    while k < atoms.len() {
        if !is_space(&atoms[k]) {
            k += 1;
            continue;
        }
        // A run of spaces, looked at once.
        let end = (k..atoms.len()).find(|&p| !is_space(&atoms[p])).unwrap_or(atoms.len());
        let before = k.checked_sub(1).map_or(0, |p| own[p]);
        let after = own.get(end).copied().unwrap_or(0);
        emphasis[k..end].fill(before & after);
        k = end;
    }
    let mut out = String::with_capacity(c.text.len() + 8);
    // Open marks with the delimiter each one was opened with.
    let mut open: Vec<(u8, &'static str)> = Vec::new();
    let marked = |i: Option<usize>| i.and_then(|i| c.attr.get(i)).is_some_and(|a| a.has(MARK));
    // What follows a web address up to a space is read as part of it, a
    // backslash too.
    let mut address = false;
    // The last dollar sign that could end an equation.
    let last_dollar = if dollars::enabled() { (1..n).rev().find(|&i| chars[i] == '$' && !chars[i - 1].is_whitespace()) } else { None };
    let mut more = more.iter().peekable();
    for (k, atom) in atoms.iter().enumerate() {
        let want = emphasis[k];
        close_to(&mut out, &mut open, want);
        while let Some((_, src)) = more.next_if(|(at, _)| *at <= first(atom)) {
            out.push_str(src);
            address = false;
        }
        let mut new = want & !open.iter().fold(0, |acc, (m, _)| acc | m);
        if new & (BOLD | ITALIC) == BOLD | ITALIC && !out.ends_with('*') {
            // Bold italic opens as one `***` run, as people write it.
            out.push_str("***");
            open.push((BOLD | ITALIC, "***"));
            new &= !(BOLD | ITALIC);
        }
        for m in [BOLD, ITALIC, STRIKE, MARK] {
            if new & m != 0 {
                open_mark(&mut out, &mut open, m);
            }
        }
        match atom {
            Atom::Char(i) => {
                let ch = chars[*i];
                let prev = i.checked_sub(1).map(|p| chars[p]);
                let next = chars.get(i + 1).copied();
                let escape = match ch {
                    _ if address => false,
                    '\\' | '*' | '_' | '`' | '[' | ']' => true,
                    // Right before a link it would make a picture of it.
                    '!' => {
                        more.peek().is_some_and(|(at, src)| *at == i + 1 && src.starts_with('['))
                            || c.attr.get(i + 1).is_some_and(|a| matches!(a.link.as_deref(), Some(Link::Url(_))))
                    }
                    '$' if dollars::enabled() => {
                        let math = |i: Option<usize>| i.and_then(|i| c.attr.get(i)).is_some_and(|a| a.math.is_some());
                        let starts = last_dollar.is_some_and(|last| *i < last) && next.is_some_and(|c| !c.is_whitespace());
                        starts || prev == Some('$') || math(i.checked_sub(1)) || math(Some(i + 1))
                    }
                    '=' if !highlighting => false,
                    // Nor may it lengthen the `==` of a highlight.
                    '=' if marked(Some(*i)) != marked(i.checked_sub(1)) || marked(Some(*i)) != marked(Some(i + 1)) => true,
                    '~' | '=' => next == Some(ch) || prev == Some(ch),
                    '<' => chars[i + 1..].starts_with(&['h', 't', 't', 'p']),
                    _ => false,
                };
                if escape {
                    out.push('\\');
                }
                out.push(ch);
                address = in_address(ch, address);
            }
            Atom::Math(i) => {
                address = false;
                if let Some(math) = &c.attr[*i].math {
                    let before = out.chars().next_back();
                    let after = chars.get(i + 1).copied();
                    out.push_str(&dollars::write(&math.tex, math.display, before, after));
                }
            }
            Atom::Code(r) => {
                address = false;
                let code: String = chars[r.clone()].iter().collect();
                let mut longest = 0;
                let mut run = 0;
                for ch in code.chars() {
                    run = if ch == '`' { run + 1 } else { 0 };
                    longest = longest.max(run);
                }
                let fence = "`".repeat(longest + 1);
                out.push_str(&fence);
                out.push_str(&code);
                out.push_str(&fence);
            }
            Atom::Link(r) => {
                let text: String = chars[r.clone()].iter().collect();
                let link = c.attr.get(r.start).and_then(|a| a.link.as_deref());
                address = link == Some(&Link::Bare);
                match link {
                    // A link atom is always a link run; written as text if not.
                    None => out.push_str(&text),
                    Some(Link::Url(dest)) => {
                        out.push('[');
                        for ch in text.chars() {
                            if matches!(ch, '[' | ']' | '\\') {
                                out.push('\\');
                            }
                            out.push(ch);
                        }
                        out.push_str("](");
                        out.push_str(dest);
                        out.push(')');
                    }
                    Some(Link::Image(dest)) => {
                        out.push_str("![");
                        out.push_str(&text);
                        out.push_str("](");
                        out.push_str(dest);
                        out.push(')');
                    }
                    Some(Link::Auto) => {
                        out.push('<');
                        out.push_str(&text);
                        out.push('>');
                    }
                    Some(Link::Bare) => out.push_str(&text),
                    Some(Link::Wiki(None)) => {
                        out.push_str("[[");
                        out.push_str(&text);
                        out.push_str("]]");
                    }
                    Some(Link::Wiki(Some(target))) => {
                        out.push_str("[[");
                        out.push_str(target);
                        out.push('|');
                        out.push_str(&text);
                        out.push_str("]]");
                    }
                }
            }
        }
    }
    close_to(&mut out, &mut open, 0);
    more.for_each(|(_, src)| out.push_str(src));
    out
}

/// Close open marks until only those in `keep` remain, innermost first, and
/// reopen any wanted mark that had to close on the way (a `***` run closes
/// as a whole).
fn close_to(out: &mut String, open: &mut Vec<(u8, &'static str)>, keep: u8) {
    let Some(lowest) = open.iter().position(|(m, _)| m & !keep != 0) else { return };
    let reopen = open[lowest..].iter().fold(0, |acc, (m, _)| acc | m) & keep;
    for (_, delim) in open.drain(lowest..).rev() {
        out.push_str(delim);
    }
    for m in [BOLD, ITALIC, STRIKE, MARK] {
        if reopen & m != 0 {
            open_mark(out, open, m);
        }
    }
}

/// Open `mark`. Bold and italic right after another `*` use underscores, so
/// two openings never merge into one `***` run.
fn open_mark(out: &mut String, open: &mut Vec<(u8, &'static str)>, mark: u8) {
    let after_star = out.ends_with('*');
    let delim = match mark {
        BOLD if after_star => "__",
        BOLD => "**",
        ITALIC if after_star => "_",
        ITALIC => "*",
        STRIKE => "~~",
        _ => "==",
    };
    out.push_str(delim);
    open.push((mark, delim));
}

/// Escape a line's first character when it would start a heading, list,
/// quote, divider, table or code fence.
pub(super) fn escape_line_start(s: &str) -> Cow<'_, str> {
    let body = s.trim_start_matches([' ', '\t']);
    let at = s.len() - body.len();
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    let insert = if digits > 0 && matches!(body.as_bytes().get(digits), Some(b'.' | b')')) {
        Some(at + digits)
    } else if body.starts_with("==") && !super::highlighting() && !body.trim_end().bytes().all(|b| b == b'=') {
        // Highlighted text when that is on again. A line of nothing but `=`
        // makes the one above a heading in other apps.
        None
    } else if matches!(body.as_bytes().first(), Some(b'#' | b'>' | b'-' | b'+' | b'*' | b'|' | b'`' | b'~' | b'=' | b'_')) {
        Some(at)
    } else {
        None
    };
    match insert {
        Some(i) => Cow::Owned(format!("{}\\{}", &s[..i], &s[i..])),
        None => Cow::Borrowed(s),
    }
}

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

/// How a line of text looks: its heading level and list marker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LineStyle {
    pub heading: u8,
    pub list: Option<List>,
    pub checked: bool,
    /// Leading spaces before a list marker (nesting).
    pub indent: usize,
}

/// A line split into its hidden prefix (`## `, `- [ ] `), its editable
/// contents, and a hidden suffix (a heading's closing hashes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LineParts {
    pub style: LineStyle,
    pub content: Range<usize>,
}

pub(crate) fn parse_line(line: &str) -> LineParts {
    let b = classify(line);
    let para = super::paragraph_style(line);
    let mut style = LineStyle { list: b.kind.list(), checked: matches!(b.kind, Block::Item(_, true)), ..Default::default() };
    let mut start = match b.kind {
        Block::Item(..) => b.indent + b.prefix,
        _ => 0,
    };
    let mut end = line.len();
    if let Block::Heading(n) = para.kind {
        style.heading = n;
        start = para.indent + para.prefix;
        let t = line[start..].trim_end();
        let before = t.trim_end_matches('#');
        if before.len() < t.len() && (before.is_empty() || before.ends_with(char::is_whitespace)) {
            end = start + before.trim_end().len();
        }
    }
    if style.heading > 0 || style.list.is_some() {
        style.indent = b.indent;
        // Spaces after a marker don't show.
        let body = &line[start..end];
        start += body.len() - body.trim_start().len();
    }
    LineParts { style, content: start..end }
}

/// The marker that gives a line `style` (nothing for plain text).
pub(super) fn line_prefix(style: LineStyle, number: usize) -> String {
    let mut s = " ".repeat(style.indent);
    match style.list {
        Some(List::Bullet) => s.push_str("- "),
        Some(List::Number) => s.push_str(&format!("{number}. ")),
        Some(List::Task) => s.push_str(if style.checked { "- [x] " } else { "- [ ] " }),
        Some(List::Quote) => s.push_str("> "),
        None => s.clear(),
    }
    if style.heading > 0 {
        s.push_str(&"#".repeat(usize::from(style.heading.min(6))));
        s.push(' ');
    }
    s
}

/// A plain line that holds images and nothing else: shown as the pictures,
/// by the rules the rest of the editor finds images with.
pub(crate) fn pictures_line(line: &str) -> bool {
    super::only_images(line)
}

/// Whether `line` would be read as `style` with `want` as its contents and
/// change nothing else about the note's structure.
fn line_reads_as(line: &str, style: LineStyle, want: &Content, empty: usize) -> bool {
    line_reading(line, style).is_some_and(|rich| rich.empty.len() <= empty && rich.content.same(want))
}

/// What `line` shows, if it reads as a line of `style` and changes nothing
/// else about the note's structure.
fn line_reading(line: &str, style: LineStyle) -> Option<Rich> {
    if super::is_fence_line(line) || pictures_line(line) || dollars::alone(line).is_some() || matches!(classify(line).kind, Block::Rule | Block::Table) {
        return None;
    }
    let parts = parse_line(line);
    (parts.style == style).then(|| parse_inline(&line[parts.content]))
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/// Raw cells of a table row (byte ranges in `line`), split like reading view.
pub(crate) fn cell_spans(line: &str) -> Vec<Range<usize>> {
    let lead = line.len() - line.trim_start().len();
    let trimmed = line.trim();
    let mut start = lead;
    let mut end = lead + trimmed.len();
    if trimmed.starts_with('|') {
        start += 1;
    }
    let row = &line[start..end];
    if row.ends_with('|') && !escaped_at(row, row.len() - 1) {
        end -= 1;
    }
    let mut cells = Vec::new();
    let mut from = start;
    let mut escaped = false;
    for (i, ch) in line[start..end].char_indices() {
        if ch == '|' && !escaped {
            cells.push(from..start + i);
            from = start + i + 1;
        }
        escaped = ch == '\\' && !escaped;
    }
    cells.push(from..end);
    cells
}

/// The editable part of a raw cell: without leading spaces and one space of
/// padding at the end (so a space typed at the end of a cell stays).
fn cell_content(line: &str, raw: Range<usize>) -> Range<usize> {
    let s = &line[raw.clone()];
    if s.trim().is_empty() {
        // After the padding's first character (whole: it may be a
        // nonbreaking space).
        let at = raw.start + s.chars().next().map_or(0, char::len_utf8);
        return at..at;
    }
    let start = raw.start + (s.len() - s.trim_start().len());
    let end = raw.end - usize::from(s.ends_with(' '));
    start..end.max(start)
}

/// A cell's Markdown inside a row: every pipe escaped.
fn encode_cell(s: &str) -> String {
    s.replace('|', "\\|")
}

fn has_end_pipe(line: &str) -> bool {
    let t = line.trim();
    t.len() > 1 && t.ends_with('|') && !escaped_at(t, t.len() - 1)
}

/// `line` rebuilt from its raw cells after `edit` changes them.
fn rebuild_row(line: &str, edit: impl FnOnce(&mut Vec<String>)) -> String {
    let indent = &line[..line.len() - line.trim_start().len()];
    let end_pipe = has_end_pipe(line);
    let mut cells: Vec<String> = cell_spans(line).into_iter().map(|r| line[r].to_owned()).collect();
    if !end_pipe {
        // The last cell may get a separator after it: spaced from it, a
        // backslash it ends with can't escape that. (Any other cell already
        // has a separator after it.)
        if let Some(last) = cells.last_mut().filter(|c| !c.ends_with(char::is_whitespace)) {
            last.push(' ');
        }
    }
    edit(&mut cells);
    // Without a closing pipe the line's end would drop a blank last cell
    // (and a lone cell would be no row).
    let closed = end_pipe || cells.len() == 1 || cells.last().is_some_and(|c| c.trim().is_empty());
    let mut out = format!("{indent}|{}", cells.join("|"));
    if closed {
        out.push('|');
    } else {
        out.truncate(out.trim_end().len());
    }
    out
}

// ---------------------------------------------------------------------------
// The document
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct Code {
    /// The code between the fences (without the last line break).
    pub body: Range<usize>,
    /// Whether any line lies between the fences.
    pub has_lines: bool,
    pub lang: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Equation {
    /// Its source, without the marks around it.
    pub tex: Range<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct Row {
    /// The row's line, without its line break.
    pub line: Range<usize>,
    /// Editable content of each cell (absolute byte ranges).
    pub cells: Vec<Range<usize>>,
}

#[derive(Clone, Debug)]
pub(crate) struct Table {
    /// The header first, then the body rows.
    pub rows: Vec<Row>,
    pub cols: usize,
    /// Where each column's text is, from the divider row.
    pub aligns: Vec<Align>,
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
    Text(LineParts),
    Rule,
    /// A line of nothing but pictures.
    Image,
    Code(Code),
    /// An equation on lines of its own.
    Equation(Equation),
    /// Shown and edited as its Markdown source (code inside a quote).
    Raw,
    Table(Table),
}

#[derive(Clone, Debug)]
pub(crate) struct Blk {
    /// The block's lines, without the last line break.
    pub range: Range<usize>,
    pub kind: Kind,
}

/// An editable part of a block: `row` and `col` pick a table cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct FieldKey {
    pub block: usize,
    pub row: usize,
    pub col: usize,
}

impl FieldKey {
    pub(crate) fn body(block: usize) -> Self {
        Self { block, row: 0, col: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldKind {
    /// A line's contents.
    Line,
    /// A table cell.
    Cell,
    /// Text that is its own source: code.
    Literal,
}

pub(crate) struct Doc {
    pub src: String,
    pub blocks: Vec<Blk>,
    /// Each block's level in a list, 0 for the outermost and other blocks.
    pub levels: Vec<u8>,
    /// The note's line break.
    pub newline: &'static str,
}

impl Default for Doc {
    fn default() -> Self {
        Doc::parse("")
    }
}

impl Doc {
    pub(crate) fn parse(text: &str) -> Doc {
        let mut lines: Vec<Range<usize>> = Vec::new();
        let mut at = 0;
        for raw in text.split_inclusive('\n') {
            let line = raw.trim_end_matches(['\r', '\n']);
            lines.push(at..at + line.len());
            at += raw.len();
        }
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let mut blocks = Vec::new();
        let mut fence = Fences::of(text);
        let mut i = 0;
        while i < lines.len() {
            let line = &text[lines[i].clone()];
            if fenced_line(line, &mut fence) {
                // Mirrors reading view: the block runs to its closing fence,
                // or until the quote it was opened in ends.
                let depth = fence_depth(fence);
                let equation = fence.equation(line);
                let mut j = i + 1;
                let mut closed = false;
                while j < lines.len() {
                    let next = &text[lines[j].clone()];
                    if depth > 0 && super::quote_prefix(next).0 < depth {
                        break;
                    }
                    let mut after = fence;
                    fenced_line(next, &mut after);
                    fence = after;
                    j += 1;
                    if fence.is_none() {
                        closed = true;
                        break;
                    }
                }
                let range = lines[i].start..lines[j - 1].end;
                let kind = if depth > 0 {
                    Kind::Raw
                } else {
                    let body_end = if closed { j - 1 } else { j };
                    let has_lines = body_end > i + 1;
                    let body = if has_lines {
                        lines[i + 1].start..lines[body_end - 1].end
                    } else {
                        let at = lines.get(i + 1).map_or(text.len(), |l| l.start);
                        at..at
                    };
                    if equation {
                        Kind::Equation(Equation { tex: body })
                    } else {
                        let lang = line.trim_start().trim_start_matches(['`', '~']).trim().to_owned();
                        Kind::Code(Code { body, has_lines, lang })
                    }
                };
                blocks.push(Blk { range, kind });
                i = j;
                continue;
            }
            let b = classify(line);
            match b.kind {
                Block::Rule => {
                    blocks.push(Blk { range: lines[i].clone(), kind: Kind::Rule });
                    i += 1;
                    continue;
                }
                Block::Table => {
                    let header = table_cells(line).count();
                    let is_table = lines.get(i + 1).is_some_and(|l| {
                        let s = &text[l.clone()];
                        s.contains('|') && separator_row(s) && table_cells(s).count() == header
                    });
                    if is_table {
                        let row = |l: &Range<usize>| {
                            let s = &text[l.clone()];
                            let cells = cell_spans(s)
                                .into_iter()
                                .map(|raw| {
                                    let c = cell_content(s, raw);
                                    l.start + c.start..l.start + c.end
                                })
                                .collect();
                            Row { line: l.clone(), cells }
                        };
                        let mut rows = vec![row(&lines[i])];
                        let mut j = i + 2;
                        while j < lines.len() && text[lines[j].clone()].trim_start().starts_with('|') {
                            rows.push(row(&lines[j]));
                            j += 1;
                        }
                        blocks.push(Blk {
                            range: lines[i].start..lines[j - 1].end,
                            kind: Kind::Table(Table { rows, cols: header, aligns: column_aligns(&text[lines[i + 1].clone()]) }),
                        });
                        i = j;
                        continue;
                    }
                }
                Block::Plain if dollars::alone(line).is_some() => {
                    let tex = dollars::alone(line).map_or(0..0, |tex| {
                        let at = lines[i].start + tex.as_ptr() as usize - line.as_ptr() as usize;
                        at..at + tex.len()
                    });
                    blocks.push(Blk { range: lines[i].clone(), kind: Kind::Equation(Equation { tex }) });
                    i += 1;
                    continue;
                }
                Block::Plain if pictures_line(line) => {
                    blocks.push(Blk { range: lines[i].clone(), kind: Kind::Image });
                    i += 1;
                    continue;
                }
                _ => {}
            }
            let mut parts = parse_line(line);
            parts.content = lines[i].start + parts.content.start..lines[i].start + parts.content.end;
            blocks.push(Blk { range: lines[i].clone(), kind: Kind::Text(parts) });
            i += 1;
        }
        // The empty line after a final line break, as in a text editor.
        if text.is_empty() || text.ends_with('\n') {
            blocks.push(Blk {
                range: text.len()..text.len(),
                kind: Kind::Text(LineParts { style: LineStyle::default(), content: text.len()..text.len() }),
            });
        }
        let mut nesting = Nesting::default();
        let levels = blocks
            .iter()
            .map(|b| {
                let line = &text[b.range.clone()];
                match &b.kind {
                    Kind::Text(LineParts { style: LineStyle { list: Some(list), .. }, .. }) => nesting.item(line, *list).min(usize::from(u8::MAX)) as u8,
                    _ => {
                        if !line.trim_start().is_empty() {
                            nesting.other(line);
                        }
                        0
                    }
                }
            })
            .collect();
        Doc { src: text.to_owned(), blocks, levels, newline }
    }

    /// The byte range just after a block, including its line break.
    fn end_with_break(&self, block: usize) -> usize {
        let end = self.blocks[block].range.end;
        if self.src[end..].starts_with("\r\n") {
            end + 2
        } else if self.src[end..].starts_with('\n') {
            end + 1
        } else {
            end
        }
    }

    pub(crate) fn field_kind(&self, key: FieldKey) -> Option<FieldKind> {
        match &self.blocks.get(key.block)?.kind {
            Kind::Text(_) if key.row == 0 && key.col == 0 => Some(FieldKind::Line),
            Kind::Code(_) | Kind::Raw if key.row == 0 && key.col == 0 => Some(FieldKind::Literal),
            Kind::Table(t) if key.row < t.rows.len() && key.col < t.cols => Some(FieldKind::Cell),
            _ => None,
        }
    }

    /// The byte range a field's source occupies (for a missing cell, an
    /// empty range at the end of its row).
    pub(crate) fn field_range(&self, key: FieldKey) -> Option<Range<usize>> {
        let b = self.blocks.get(key.block)?;
        match &b.kind {
            Kind::Text(p) => Some(p.content.clone()),
            Kind::Code(c) => Some(c.body.clone()),
            Kind::Raw => Some(b.range.clone()),
            Kind::Table(t) => {
                let row = t.rows.get(key.row)?;
                Some(row.cells.get(key.col).cloned().unwrap_or(row.line.end..row.line.end))
            }
            Kind::Rule | Kind::Image | Kind::Equation(_) => None,
        }
    }

    /// A field's Markdown (a cell's with its escaped pipes decoded).
    pub(crate) fn field_source(&self, key: FieldKey) -> Cow<'_, str> {
        let Some(range) = self.field_range(key) else { return Cow::Borrowed("") };
        let s = &self.src[range];
        match self.field_kind(key) {
            Some(FieldKind::Cell) => decode_pipes(s),
            _ => Cow::Borrowed(s),
        }
    }

    /// Where source byte `at` falls in a field's source as
    /// [`Self::field_source`] gives it (a cell's escaped pipes decoded).
    pub(crate) fn field_offset(&self, key: FieldKey, at: usize) -> usize {
        let Some(range) = self.field_range(key) else { return 0 };
        let at = at.clamp(range.start, range.end);
        match self.field_kind(key) {
            Some(FieldKind::Cell) => {
                // Between `\` and the pipe it escapes is the pipe's place. The
                // pipe after the cell is its border, never escaped.
                let escaped = at > range.start
                    && at < range.end
                    && self.src[at..].starts_with('|')
                    && escaped_at(&self.src[range.start..], at - range.start);
                decode_pipes(&self.src[range.start..at - usize::from(escaped)]).len()
            }
            _ => at - range.start,
        }
    }

    /// The visible content of a field.
    pub(crate) fn rich(&self, key: FieldKey) -> Rich {
        let source = self.field_source(key);
        match self.field_kind(key) {
            Some(FieldKind::Literal) => Rich::literal(&source),
            Some(_) => parse_inline(&source),
            None => Rich::default(),
        }
    }

    /// Whether spaces at the start of the field's text show.
    fn keeps_lead(&self, key: FieldKey) -> bool {
        match self.field_kind(key) {
            Some(FieldKind::Line) => self.line(key.block).is_none_or(|p| p.style == LineStyle::default()),
            Some(FieldKind::Cell) => false,
            Some(FieldKind::Literal) | None => true,
        }
    }

    /// The whole note with a field's source replaced by `new` (a cell's
    /// pipes get escaped).
    pub(crate) fn replace_field(&self, key: FieldKey, new: &str) -> String {
        let Some((range, new)) = self.field_edit(key, new) else { return self.src.clone() };
        let out = [&self.src[..range.start], &new, &self.src[range.end..]].concat();
        if matches!(self.blocks[key.block].kind, Kind::Code(_)) {
            return self.keep_fenced(key.block, out);
        }
        out
    }

    /// The part of the note that changes when a field's source is replaced
    /// by `new`, a cell's whole row, and what it becomes.
    fn field_edit(&self, key: FieldKey, new: &str) -> Option<(Range<usize>, String)> {
        let range = self.field_range(key)?;
        Some(match &self.blocks[key.block].kind {
            Kind::Table(t) => {
                let row = &t.rows[key.row];
                let line = &self.src[row.line.clone()];
                let encoded = encode_cell(new);
                let new_line = if key.col < row.cells.len() {
                    let rel = range.start - row.line.start..range.end - row.line.start;
                    // A space at the end of the text needs padding after it,
                    // or it would read as the padding itself; so does a
                    // lone backslash, or it would escape the next pipe.
                    let trailing = encoded.bytes().rev().take_while(|&b| b == b'\\').count();
                    let after = &line[rel.end..];
                    // The last cell of a row without a closing pipe ends with
                    // the line, which drops spaces at its end: they need one.
                    let open_end = key.col + 1 == row.cells.len() && !has_end_pipe(line);
                    // So does an empty one: its pipe would read as the
                    // row's closing one.
                    let pad = if open_end && (encoded.trim().is_empty() || encoded.ends_with(char::is_whitespace)) {
                        " |"
                    } else if (encoded.ends_with(' ') && !after.starts_with(' ')) || (trailing % 2 == 1 && after.starts_with('|')) {
                        " "
                    } else {
                        ""
                    };
                    let after = if open_end && !pad.is_empty() { after.trim_end() } else { after };
                    format!("{}{}{}{}", &line[..rel.start], encoded, pad, after)
                } else {
                    let mut s = line.trim_end().to_owned();
                    if !has_end_pipe(line) {
                        s.push_str(" |");
                    }
                    for c in row.cells.len()..=key.col {
                        if c == key.col {
                            s.push(' ');
                            s.push_str(&encoded);
                            s.push_str(" |");
                        } else {
                            s.push_str("  |");
                        }
                    }
                    s
                };
                (row.line.clone(), new_line)
            }
            Kind::Code(c) if !c.has_lines && !new.is_empty() => {
                // The first code line needs a line of its own, after the
                // opening fence's line break (one ending the note has none).
                let before = if self.src[..range.start].ends_with('\n') { "" } else { self.newline };
                (range.start..range.start, [before, new, self.newline].concat())
            }
            _ => (range, new.to_owned()),
        })
    }

    /// `text`, this note with code block `block`'s code changed, with the
    /// block's fences made longer than any line of the new code that would
    /// close it: backticks typed or pasted on a line of their own stay code
    /// instead of ending the block.
    fn keep_fenced(&self, block: usize, text: String) -> String {
        let Some(Blk { range, kind: Kind::Code(code) }) = self.blocks.get(block) else { return text };
        let open_end = range.start + self.src[range.clone()].find(['\r', '\n']).unwrap_or(range.len());
        let Some(fence) = super::fence_marker(&self.src[range.start..open_end]) else { return text };
        let closed = if code.has_lines { range.end > code.body.end } else { range.end > open_end };
        // The closing fence's line, in `text`.
        let grew = text.len() as isize - self.src.len() as isize;
        let close = closed.then(|| {
            let start = self.src[..range.end].rfind('\n').map_or(0, |p| p + 1);
            start.saturating_add_signed(grew)..range.end.saturating_add_signed(grew)
        });
        let body_start = text[open_end..].find('\n').map_or(text.len(), |p| open_end + p + 1);
        let body_end = close.as_ref().map_or(text.len(), |c| c.start).max(body_start);
        let Some(lines) = text.get(body_start..body_end) else { return text };
        let closes = |line: &str| {
            let mut state = Fences::from(fence);
            fenced_line(line, &mut state);
            state.is_none()
        };
        if !lines.lines().any(closes) {
            return text;
        }
        let run = |line: &str| line.trim_start_matches([' ', '\t']).bytes().take_while(|&b| b == fence.0).count();
        let longer = char::from(fence.0).to_string().repeat(lines.lines().map(run).max().unwrap_or(0) + 1);
        // A fence line's run of marks, to swap for the longer one.
        let marks = |line: Range<usize>| {
            let at = line.end - text[line.clone()].trim_start_matches([' ', '\t']).len();
            at..at + run(&text[line])
        };
        let mut edits = vec![Edit { range: marks(range.start..open_end), text: longer.clone() }];
        if let Some(close) = close.filter(|c| c.end <= text.len()) {
            edits.push(Edit { range: marks(close), text: longer });
        }
        apply(&text, &edits)
    }

    /// The block holding source byte `at` (the last one starting at or
    /// before it).
    pub(crate) fn block_at(&self, at: usize) -> usize {
        self.blocks.partition_point(|b| b.range.start <= at).saturating_sub(1)
    }

    /// Where source byte `at` is, as a field and caret position (or a whole
    /// block for images and dividers).
    pub(crate) fn locate(&self, at: usize) -> Caret {
        match self.field_at(at) {
            Ok(key) => Caret::Field(key, Field::new(self, key).visible(at)),
            Err(block) => Caret::Block(block),
        }
    }

    /// The field holding source byte `at`, or the block when that is a
    /// divider or a line of pictures.
    fn field_at(&self, at: usize) -> Result<FieldKey, usize> {
        let block = self.block_at(at);
        match self.blocks.get(block).map(|b| &b.kind) {
            Some(Kind::Rule | Kind::Image | Kind::Equation(_)) => Err(block),
            Some(Kind::Table(t)) => {
                let row = t.rows.partition_point(|r| r.line.start <= at).saturating_sub(1);
                let cells = t.rows.get(row).map_or(&[][..], |r| &r.cells);
                let col = cells.partition_point(|c| c.start <= at).saturating_sub(1).min(t.cols.saturating_sub(1));
                Ok(FieldKey { block, row, col })
            }
            _ => Ok(FieldKey::body(block)),
        }
    }

    /// The source byte offset of a caret position.
    pub(crate) fn offset(&self, key: FieldKey, at: usize) -> usize {
        Field::new(self, key).offset(at)
    }

    /// The note's byte offset of byte `rel` of a field's source as
    /// [`Self::field_source`] gives it (a cell's escaped pipes decoded).
    pub(crate) fn source_offset(&self, key: FieldKey, rel: usize) -> usize {
        let Some(range) = self.field_range(key) else {
            return self.blocks.get(key.block).map_or(self.src.len(), |b| b.range.start);
        };
        if self.field_kind(key) == Some(FieldKind::Cell) {
            // Decoded offsets differ from the row's by one per escaped pipe.
            let source = self.field_source(key);
            let pipes = source.get(..rel).unwrap_or(&source).matches('|').count();
            return (range.start + rel + pipes).min(range.end);
        }
        (range.start + rel).min(range.end)
    }

    /// The line number (from 0) a byte offset is on.
    pub(crate) fn line_index(&self, at: usize) -> usize {
        self.src[..at.min(self.src.len())].bytes().filter(|b| *b == b'\n').count()
    }



    pub(crate) fn last_field(&self, block: usize) -> Option<FieldKey> {
        match &self.blocks.get(block)?.kind {
            Kind::Text(_) | Kind::Code(_) | Kind::Raw => Some(FieldKey::body(block)),
            Kind::Table(t) => Some(FieldKey { block, row: t.rows.len() - 1, col: t.cols - 1 }),
            Kind::Rule | Kind::Image | Kind::Equation(_) => None,
        }
    }

    pub(crate) fn table(&self, block: usize) -> Option<&Table> {
        match &self.blocks.get(block)?.kind {
            Kind::Table(t) => Some(t),
            _ => None,
        }
    }

    pub(crate) fn line(&self, block: usize) -> Option<&LineParts> {
        match &self.blocks.get(block)?.kind {
            Kind::Text(p) => Some(p),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Edits
// ---------------------------------------------------------------------------

/// Where the caret goes after an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Caret {
    /// A caret position in a field of the edited note.
    Field(FieldKey, usize),
    /// An image or divider, selected as a whole.
    Block(usize),
    /// A source byte offset in the edited note.
    Source(usize),
}

/// An edited note and where its caret goes.
#[derive(Clone, Debug)]
pub(crate) struct Change {
    pub text: String,
    pub caret: Caret,
}

/// What to write when no way of writing a field shows the wanted styles
/// (inline code can't start with a backtick: the reader takes a code span
/// exactly as written).
#[derive(Clone, Copy)]
enum Unwritable<'a> {
    /// Leave the field as it is: a change of style that can't be made.
    Keep,
    /// The first of these styles that can be written instead (typed text as
    /// plain text, then the code or link it touches too, the rest of the
    /// field as it was); failing those, the wanted text in a line that stays
    /// a line and a cell that stays one cell.
    As(&'a [Content]),
}

/// Candidate sources for a field after `range` (visible) becomes `insert`:
/// the plain splice at each place the gap allows, then with the inserted
/// text escaped.
fn splices(rich: &Rich, src: &str, range: &Range<usize>, insert: &str) -> Vec<String> {
    let mut spans: Vec<Range<usize>> = Vec::new();
    if range.is_empty() {
        spans.extend(rich.gap(range.start).into_iter().map(|p| p..p));
    } else {
        // Also try removing the markup around the deleted text, so deleting
        // a whole bold word leaves no empty `****` behind.
        let span = rich.span(range);
        let lo = rich.hidden_ending_at(span.start);
        let hi = rich.hidden_starting_at(span.end);
        spans.push(span.clone());
        if let Some(lo) = lo {
            spans.push(lo..span.end);
        }
        if let Some(hi) = hi {
            spans.push(span.start..hi);
        }
        if let (Some(lo), Some(hi)) = (lo, hi) {
            spans.push(lo..hi);
        }
    }
    // A web address before it would take backslashes up to its end.
    let before = rich.content.text.chars().zip(&rich.content.attr).take(range.start);
    let address = before.fold(false, |address, (c, a)| in_address(c, address || a.link.as_deref() == Some(&Link::Bare)));
    let rest = if address { insert.find(super::ends_url).unwrap_or(insert.len()) } else { 0 };
    let escaped = insert[..rest].to_owned() + &escape_text(&insert[rest..]);
    let mut out = Vec::with_capacity(spans.len() * 2);
    for text in [insert, escaped.as_str()] {
        for s in &spans {
            out.push(format!("{}{}{}", &src[..s.start], text, &src[s.end..]));
            out.extend(address_as_text(&src[..s.start], text, &src[s.end..]));
        }
        if escaped == insert {
            break;
        }
    }
    out
}

/// `before`, `insert` and `after` with the web address that ends right at
/// `after` as text, if there is one: it would take what follows it as its own,
/// a picture too.
fn address_as_text(before: &str, insert: &str, after: &str) -> Option<String> {
    if after.is_empty() || after.starts_with(super::ends_url) || insert.is_empty() {
        return None;
    }
    let mut line = format!("{before}{insert}");
    let word = after_space(&line);
    let colon = line[word..].find("https://").map(|at| at + 5).or_else(|| line[word..].find("http://").map(|at| at + 4))?;
    line.insert(word + colon, '\\');
    Some(line + after)
}

/// Where the last word of `line` starts, as far as web addresses go.
fn after_space(line: &str) -> usize {
    line.char_indices().rfind(|(_, c)| super::ends_url(*c)).map_or(0, |(at, c)| at + c.len_utf8())
}

/// `line` with the hashes it ends with escaped.
fn shown_hashes(line: &str) -> String {
    let text = line.trim_end_matches('#');
    format!("{text}\\{}", &line[text.len()..])
}

/// `want` without styles and links but web addresses, which take no escapes.
fn addresses(want: &Content, empties: &Empties) -> String {
    let bare = |a: &Attr| a.link.as_deref() == Some(&Link::Bare);
    let attr = want.attr.iter().map(|a| if bare(a) { Attr { marks: 0, ..a.clone() } } else { a.only(0) }).collect();
    markdown_with(&Content { text: want.text.clone(), attr }, &empties.kept)
}

/// A web address in a field, a link or text.
struct Address {
    /// Its characters, up to what it touches.
    own: Range<usize>,
    colon: usize,
    /// Whether it touches a link, code, an equation, a picture or text in
    /// another style.
    /// As a link it would take that as its own, up to the next space.
    touched: bool,
}

/// The web addresses in `c`, with `empty`, its links and pictures without
/// text.
fn web_addresses(c: &Content, empty: &[(usize, String)]) -> Vec<Address> {
    let mut found = Vec::new();
    if !c.text.contains("://") {
        return found;
    }
    let chars: Vec<char> = c.text.chars().collect();
    let bare = |a: &Attr| a.link.as_deref() == Some(&Link::Bare);
    // Where the text of one style and the word around the last address end:
    // one in it ends there too.
    let (mut style_end, mut word_end) = (0, 0);
    let (mut colon, mut byte) = (0, 0);
    for (at, _) in c.text.match_indices("://") {
        colon += c.text[byte..at].chars().count();
        byte = at;
        let Some(scheme) = ["https", "http"].into_iter().find(|scheme| c.text[..at].ends_with(scheme)) else { continue };
        let start = colon - scheme.len();
        let marks = c.attr[start].marks;
        if start >= word_end {
            word_end = (colon..chars.len()).find(|&i| super::ends_url(chars[i])).unwrap_or(chars.len());
        }
        if start >= style_end {
            let one = |a: &Attr| a.marks == marks && !a.has(CODE) && a.math.is_none() && (a.link.is_none() || bare(a));
            style_end = start + c.attr[start..word_end].iter().take_while(|a| one(a)).count();
        }
        // Up to a picture that shows nothing.
        let hidden = empty.iter().map(|(at, _)| *at).find(|at| (colon + 3..=style_end).contains(at));
        let own = start..hidden.unwrap_or(style_end);
        if own.end < colon + 3 {
            continue;
        }
        // The reader leaves the end of the address's own style and the
        // punctuation behind that out of it.
        let left_out = |i: usize| {
            let a = &c.attr[i];
            a.link.is_none() && a.marks & !marks == 0 && matches!(chars[i], '.' | ',' | ';' | ':' | '!' | '?' | ')')
        };
        let touched = hidden.is_some() || own.end < word_end && {
            let a = &c.attr[own.end];
            match a.link.as_deref() {
                // It ends where `<https://…>` starts, and part of it in another
                // style stays one with it.
                Some(Link::Auto) => a.has(CODE),
                Some(Link::Bare) => a.has(CODE) || !a.same_link(&c.attr[start]),
                Some(_) => true,
                None => !(own.end..word_end).all(left_out),
            }
        };
        found.push(Address { own, colon, touched });
    }
    found
}

/// `c` with links for just the web addresses that touch nothing, whatever
/// was one before: the reader takes those for links, which show a backslash
/// in them, and no others.
fn addresses_linked<'a>(c: &'a Content, empty: &[(usize, String)]) -> Cow<'a, Content> {
    let mut linked = Cow::Borrowed(c);
    let bare = |a: &Attr| a.link.as_deref() == Some(&Link::Bare);
    let chars: Vec<char> = if c.attr.iter().any(bare) { c.text.chars().collect() } else { Vec::new() };
    let mut i = 0;
    while i < chars.len() {
        let len = c.attr[i..].iter().take_while(|a| bare(a) && a.same_link(&c.attr[i])).count();
        if len > 0 && super::bare_url(&chars[i..i + len].iter().collect::<String>()).is_none() {
            linked.to_mut().attr[i..i + len].iter_mut().for_each(|a| a.link = None);
        }
        i += len.max(1);
    }
    for Address { own, colon, touched } in web_addresses(&linked, empty) {
        if touched || linked.attr[colon].link.is_some() {
            continue;
        }
        let text = linked.slice(own.clone()).text;
        let len = super::bare_url(&text).map_or(0, |url| url.chars().count());
        for a in linked.to_mut().attr[own].iter_mut().take(len) {
            *a = Attr::new_link(a.marks, Link::Bare);
        }
    }
    linked
}

/// `want` with web addresses as text, if it has any: those that touch
/// something, or `all` of them.
fn addresses_apart(want: &Content, empties: &Empties, all: bool) -> Option<String> {
    let mut text = addresses_linked(want, &empties.kept).into_owned();
    let mut hidden = empties.kept.clone();
    for Address { own, colon, .. } in web_addresses(want, &empties.kept).into_iter().filter(|a| all || a.touched) {
        for a in &mut text.attr[own] {
            a.link = None;
        }
        let at = hidden.iter().take_while(|(at, _)| *at <= colon).count();
        hidden.insert(at, (colon, "\\".to_owned()));
    }
    (hidden.len() > empties.kept.len()).then(|| write_markdown(&text, &hidden))
}

/// `change`, made to `old`, with the web addresses that were text for what
/// they touched (see [`addresses_apart`]) links where they touch nothing.
pub(crate) fn addresses_again(old: &Doc, change: Change) -> Change {
    const TEXT: &str = "\\://";
    if !change.text.contains(TEXT) {
        return change;
    }
    let (was, now) = (old.src.as_bytes(), change.text.as_bytes());
    let start = was.iter().zip(now).take_while(|(a, b)| a == b).count();
    let same = was[start..].iter().rev().zip(now[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    // The changed fields with `what` in them.
    let fields = |doc: &Doc, what: &str| {
        let changed = |r: &Range<usize>| r.end >= start && r.start <= doc.src.len() - same && doc.src[r.clone()].contains(what);
        let mut keys = Vec::new();
        for (i, b) in doc.blocks.iter().enumerate().filter(|(_, b)| changed(&b.range)) {
            match &b.kind {
                Kind::Text(_) => keys.push(FieldKey::body(i)),
                Kind::Table(t) => {
                    for (row, r) in t.rows.iter().enumerate() {
                        let cells = r.cells.iter().take(t.cols).enumerate().filter(|(_, cell)| changed(cell));
                        keys.extend(cells.map(|(col, _)| FieldKey { block: i, row, col }));
                    }
                }
                _ => {}
            }
        }
        keys
    };
    // Those that were text because they had to be, with where in the note, and
    // those that were text all the same. One that was a link and is text now
    // was made that.
    let (mut had_to, mut escaped) = (Vec::new(), HashSet::new());
    for key in fields(old, "://") {
        let (field, src) = (Field::new(old, key), old.field_source(key));
        for a in web_addresses(&field.rich.content, &field.rich.empty) {
            if !a.touched && field.rich.content.attr[a.colon].link.is_some() {
                continue;
            }
            let text = field.rich.content.slice(a.own.clone()).text;
            let link = || as_links(old, key, &field.rich, &src, std::slice::from_ref(&a), true);
            if a.touched || escaped_colon(&field.rich, &src, &a).is_none() || link().is_none() {
                had_to.push((field.offset(a.colon), text));
            } else {
                escaped.insert(text);
            }
        }
    }
    if had_to.is_empty() {
        return change;
    }
    let (len, new_len) = (old.src.len(), change.text.len());
    // Whether the one at `at` now is one of them: by its place, or by its
    // text where the places moved; by both if one that was text all the same
    // had that text.
    let known = |at: usize, text: String| {
        let (places, sure) = match at {
            at if at < start => (at..at + 1, true),
            at if at >= new_len - same => (at + len - new_len..at + len - new_len + 1, true),
            _ => (start..(len - same).max(start + 1), false),
        };
        let mut there = had_to.iter().filter(|(at, _)| places.contains(at));
        let like = |was: &str| was.starts_with(&text) || text.starts_with(was);
        match escaped.contains(&text) {
            true => sure && there.any(|(_, was)| like(was)),
            false => there.any(|(_, was)| sure || like(was)),
        }
    };
    let mut doc = Doc::parse(&change.text);
    let mut new = Vec::new();
    for key in fields(&doc, TEXT) {
        let (field, src) = (Field::new(&doc, key), doc.field_source(key));
        let mut free = web_addresses(&field.rich.content, &field.rich.empty);
        free.retain(|a| !a.touched && escaped_colon(&field.rich, &src, a).is_some());
        let texts = free.len();
        free.retain(|a| known(field.offset(a.colon), field.rich.content.slice(a.own.clone()).text));
        new.extend(as_links(&doc, key, &field.rich, &src, &free, free.len() == texts).map(|src| (key, src)));
    }
    if new.is_empty() {
        return change;
    }
    // The same place, whatever changes before it.
    let caret = match change.caret {
        Caret::Source(at) => doc.locate(at),
        caret => caret,
    };
    loop {
        // All at once, but for cells of one row.
        let (mut text, mut end, mut later) = (String::with_capacity(doc.src.len()), 0, Vec::new());
        for (key, src) in new {
            match doc.field_edit(key, &src) {
                Some((range, with)) if range.start >= end => {
                    text.push_str(&doc.src[end..range.start]);
                    text.push_str(&with);
                    end = range.end;
                }
                _ => later.push((key, src)),
            }
        }
        text.push_str(&doc.src[end..]);
        if end == 0 || later.is_empty() {
            return Change { text, caret };
        }
        doc = Doc::parse(&text);
        new = later;
    }
}

/// Where the backslash is that makes address `a` of a field text.
fn escaped_colon(rich: &Rich, src: &str, a: &Address) -> Option<usize> {
    let at = rich.src[a.colon].end.checked_sub(2)?;
    (rich.content.attr[a.colon].link.is_none() && src[at..].starts_with("\\://")).then_some(at)
}

/// The field's source `src` with the addresses `free` of it, which are text
/// and touch nothing, as links: written without their escapes where that
/// reads the same, else, if it `may` be, the whole field written again.
fn as_links(doc: &Doc, key: FieldKey, rich: &Rich, src: &str, free: &[Address], may: bool) -> Option<String> {
    let same = |r: &Rich| r.content.same(&rich.content) && r.empty == rich.empty;
    let without = |some: &[&Address]| Some(without_escapes(rich, src, some)).filter(|new| same(&parse_inline(new)));
    let all: Vec<&Address> = free.iter().collect();
    if all.is_empty() {
        return None;
    }
    if let Some(new) = without(&all) {
        return Some(new);
    }
    // What stands before one may need the escape, as in `<https\://a.b>`.
    let reads = |new: &String| {
        let read = match doc.line(key.block) {
            Some(parts) => {
                let line = &doc.blocks[key.block].range;
                line_reading(&[&doc.src[line.start..parts.content.start], new, &doc.src[parts.content.end..line.end]].concat(), parts.style)
            }
            None => cell_reading(new, &Empties::just(rich.empty.clone())),
        };
        read.is_some_and(|r| same(&r) && free.iter().all(|a| r.content.attr[a.colon].link.is_some()))
    };
    if may {
        let again = markdown_with(&rich.content, &rich.empty);
        let started = escape_line_start(&again).into_owned();
        if let Some(new) = [again, started].into_iter().find(reads) {
            return Some(new);
        }
    }
    // Else those that can be.
    let (mut found, mut done, mut left) = (None, Vec::new(), vec![&all[..]]);
    while let Some(some) = left.pop() {
        let with = [&done[..], some].concat();
        if let Some(new) = without(&with) {
            (found, done) = (Some(new), with);
        } else if some.len() > 1 {
            let (a, b) = some.split_at(some.len() / 2);
            left.extend([b, a]);
        }
    }
    found
}

/// The field's source `src` with its addresses `free` as they are without
/// escapes.
fn without_escapes(rich: &Rich, src: &str, free: &[&Address]) -> String {
    let (mut out, mut end) = (String::with_capacity(src.len()), 0);
    for a in free {
        // (One can be part of another.)
        if let Some(from) = escaped_colon(rich, src, a).filter(|from| *from >= end) {
            let to = rich.src[a.own.end - 1].end;
            out.push_str(&src[end..from]);
            out.push_str(&unescaped(&src[from..to]));
            end = to;
        }
    }
    out + &src[end..]
}

/// `text` without the backslashes that escape something: a web address takes
/// none but for a backslash of its own.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut slash = false;
    while let Some(c) = chars.next() {
        let escaped = if c == '\\' { chars.next_if(char::is_ascii_punctuation) } else { None };
        let c = escaped.unwrap_or(c);
        if slash && c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
        slash = c == '\\';
    }
    out
}

/// `want` without styles and links but those that don't show, if it has any.
fn plain_with(want: &Content, empties: &Empties) -> Option<String> {
    let plain = || Content { text: want.text.clone(), attr: want.attr.iter().map(|a| a.only(0)).collect() };
    (!empties.kept.is_empty()).then(|| markdown_with(&plain(), &empties.kept))
}

/// The text of `want` without styles and links, every sign of markup in it
/// escaped. Its equations are more than text: they stay.
fn text_only(want: &Content) -> String {
    if want.attr.iter().all(|a| a.math.is_none()) {
        return escape_text(&want.text);
    }
    let mut out = String::new();
    let mut from = 0;
    for ((at, c), attr) in want.text.char_indices().zip(&want.attr) {
        let Some(math) = &attr.math else { continue };
        let end = at + c.len_utf8();
        out.push_str(&escape_text(&want.text[from..at]));
        let after = want.text[end..].chars().next();
        out.push_str(&dollars::write(&math.tex, math.display, out.chars().next_back(), after));
        from = end;
    }
    out + &escape_text(&want.text[from..])
}

/// Ways to write a text line showing `want`, keeping `prefix`/`suffix`:
/// `cands` (the user's own Markdown) first, then written out again, and
/// plain text last.
fn line_ways(prefix: &str, suffix: &str, want: &Content, empties: &Empties, cands: &[String]) -> Vec<String> {
    let canonical = markdown_with(want, &empties.kept);
    let started = escape_line_start(&canonical).into_owned();
    let mut all: Vec<String> = cands.iter().map(|c| format!("{prefix}{c}{suffix}")).collect();
    all.push(format!("{prefix}{canonical}{suffix}"));
    all.push(format!("{prefix}{started}{suffix}"));
    // A heading's closing hashes can swallow a trailing space.
    all.push(format!("{prefix}{started}"));
    if want.text.ends_with('#') {
        // Hashes that end a heading don't show.
        let ends: Vec<_> = all.iter().filter(|line| line.ends_with('#')).map(|line| shown_hashes(line)).collect();
        all.extend(ends);
    }
    let apart = [false, true].into_iter().filter_map(|all| addresses_apart(want, empties, all));
    for text in apart.chain([addresses(want, empties)]) {
        all.push(format!("{prefix}{text}"));
        all.push(format!("{prefix}{}", escape_line_start(&text)));
    }
    all.extend(plain_with(want, empties).map(|text| format!("{prefix}{}", escape_line_start(&text))));
    all.push(format!("{prefix}{}", escape_line_start(&text_only(want))));
    all
}

/// The first way to write a text line that reads as `style` showing `want`.
fn line_with(prefix: &str, suffix: &str, style: LineStyle, want: &Content, empties: &Empties, cands: &[String]) -> Option<String> {
    let reads = |line: &String| line_reading(line, style).is_some_and(|r| empties.fit(&r) && r.content.same(want));
    line_ways(prefix, suffix, want, empties, cands).into_iter().find(reads)
}

/// When no way shows `want`'s styles: the first that shows its text and
/// keeps the note's structure (never a code fence), else its text alone.
fn line_text(prefix: &str, suffix: &str, style: LineStyle, want: &Content, empties: &Empties, cands: &[String]) -> String {
    let mut ways = line_ways(prefix, suffix, want, empties, cands);
    let plain = ways.pop().unwrap_or_default();
    let shows = |line: &String| line_reading(line, style).is_some_and(|r| empties.fit(&r) && r.content.text == want.text);
    ways.into_iter().find(shows).unwrap_or_else(|| match empties.gone() {
        Some(gone) => line_text(prefix, suffix, style, want, &gone, cands),
        None => plain,
    })
}

/// Text no reading rule applies to, wherever a line has it.
fn no_markup(text: &str) -> bool {
    text.trim_start().starts_with(char::is_alphabetic)
        && !text.contains(['\\', '*', '_', '`', '[', ']', '~', '=', '<', '#', '|', '$'])
        && !text.contains("http")
}

/// A new line of `style` that shows `want` (`number` in a numbered list),
/// if there is a way to write one.
pub(super) fn new_line(style: LineStyle, number: usize, want: &Content) -> Option<String> {
    let prefix = line_prefix(style, number);
    if !want.styled() {
        let line = prefix.clone() + &want.text;
        if no_markup(&want.text) || line_reads_as(&line, style, want, 0) {
            return Some(line);
        }
    }
    // Nearly always right, and cheaper than writing it every way.
    let mut line = format!("{prefix}{}", markdown(want));
    if style.heading > 0 && line.ends_with('#') {
        // Hashes that end a heading don't show.
        line = shown_hashes(&line);
    }
    if line_reads_as(&line, style, want, 0) {
        return Some(line);
    }
    line_with(&prefix, "", style, want, &Empties::default(), &[])
}

/// A new cell's Markdown showing `want`, if there is a way to write one.
pub(super) fn new_cell(want: &Content) -> Option<String> {
    if no_markup(&want.text) && !want.styled() {
        return Some(want.text.clone());
    }
    let want = &*cell_equations(want);
    cell_with(want, &Empties::default(), &[])
}

/// What a cell written as `c` shows, if it stays one cell.
fn cell_reading(c: &str, empties: &Empties) -> Option<Rich> {
    let encoded = encode_cell(c);
    // Leading spaces and the end padding don't belong to the cell.
    let one = !encoded.starts_with(char::is_whitespace) && cell_spans(&format!("|{encoded}|")).len() == 1;
    one.then(|| parse_inline(&decode_pipes(&encoded))).filter(|r| empties.fit(r))
}

/// Ways to write a cell showing `want`: `cands` first, plain text last.
fn cell_ways(want: &Content, empties: &Empties, cands: &[String]) -> Vec<String> {
    let mut all = cands.to_vec();
    all.push(markdown_with(want, &empties.kept));
    all.extend([false, true].into_iter().filter_map(|all| addresses_apart(want, empties, all)));
    all.push(addresses(want, empties));
    all.extend(plain_with(want, empties));
    all.push(text_only(want));
    all
}

/// The first way to write a cell that shows `want`.
fn cell_with(want: &Content, empties: &Empties, cands: &[String]) -> Option<String> {
    cell_ways(want, empties, cands).into_iter().find(|c| cell_reading(c, empties).is_some_and(|r| r.content.same(want)))
}

/// When no way shows `want`'s styles: the first that shows its text in one
/// cell, else its text alone.
fn cell_text(want: &Content, empties: &Empties, cands: &[String]) -> String {
    let mut ways = cell_ways(want, empties, cands);
    let plain = ways.pop().unwrap_or_default();
    let shows = |c: &String| cell_reading(c, empties).is_some_and(|r| r.content.text == want.text);
    ways.into_iter().find(shows).unwrap_or_else(|| match empties.gone() {
        Some(gone) => cell_text(want, &gone, cands),
        None => plain,
    })
}

/// Write `want` into a field, preferring `cands`; `unwritable` says what to
/// do when no way of writing it shows `want`.
fn write_field(doc: &Doc, key: FieldKey, want: &Content, empties: &Empties, cands: Vec<String>, unwritable: Unwritable) -> String {
    let instead = match unwritable {
        Unwritable::As(loose) => Some(loose),
        Unwritable::Keep => None,
    };
    // As wanted, else as one of `instead`, each keeping links and pictures
    // without text if there is a way to.
    let first = |with: &dyn Fn(&Content, &Empties) -> Option<String>| {
        let ways = |empties: &Empties| with(want, empties).or_else(|| instead.into_iter().flatten().find_map(|c| with(c, empties)));
        ways(empties).or_else(|| empties.gone().filter(|_| instead.is_some()).and_then(|gone| ways(&gone)))
    };
    match doc.field_kind(key) {
        Some(FieldKind::Line) => {
            let b = &doc.blocks[key.block];
            let Kind::Text(parts) = &b.kind else { return doc.src.clone() };
            let prefix = &doc.src[b.range.start..parts.content.start];
            let suffix = &doc.src[parts.content.end..b.range.end];
            let line = match first(&|want, empties| line_with(prefix, suffix, parts.style, want, empties, &cands)) {
                Some(line) => line,
                None if instead.is_none() => return doc.src.clone(),
                None => line_text(prefix, suffix, parts.style, want, empties, &cands),
            };
            format!("{}{}{}", &doc.src[..b.range.start], line, &doc.src[b.range.end..])
        }
        Some(FieldKind::Cell) => {
            let want = &*cell_equations(want);
            let cell = match first(&|want, empties| cell_with(&cell_equations(want), empties, &cands)) {
                Some(cell) => cell,
                None if instead.is_none() => return doc.src.clone(),
                None => cell_text(want, empties, &cands),
            };
            doc.replace_field(key, &cell)
        }
        Some(FieldKind::Literal) => doc.replace_field(key, &want.text),
        None => doc.src.clone(),
    }
}

/// What typing writes when the styles it would take can't be written, in
/// the order to try them: `want` with characters `typed` as plain text
/// (keeping emphasis); then also the code or link run touching them on one
/// side, then on both, as when a deletion leaves inline code ending with a
/// backtick, next to a picture that can stay one.
fn typed_plain(want: &Content, typed: Range<usize>) -> Vec<Content> {
    let plain = |a: &Attr| a.only(a.marks & EMPHASIS);
    let mut loose = want.clone();
    for a in loose.attr.get_mut(typed.clone()).into_iter().flatten() {
        *a = plain(a);
    }
    let n = loose.len();
    // The code or link run holding character `i`.
    let run = |i: usize| {
        let a = &loose.attr[i];
        if a.link.is_some() {
            link_extent(&loose, i)
        } else if a.has(CODE) {
            let code = |j: &usize| loose.attr[*j].has(CODE) && loose.attr[*j].link.is_none();
            let start = (0..i).rev().take_while(code).last().unwrap_or(i);
            Some(start..(i..n).take_while(code).last().map_or(i + 1, |e| e + 1))
        } else {
            None
        }
    };
    let mut runs: Vec<Range<usize>> =
        [typed.start.checked_sub(1), Some(typed.end).filter(|&e| e < n)].into_iter().flatten().filter_map(run).collect();
    runs.dedup();
    let relaxed = |runs: &[Range<usize>]| {
        let mut c = loose.clone();
        for r in runs {
            for a in &mut c.attr[r.clone()] {
                *a = plain(a);
            }
        }
        c.normalized()
    };
    let mut ways = vec![relaxed(&[])];
    if runs.len() == 2 {
        ways.extend(runs.iter().map(|r| relaxed(std::slice::from_ref(r))));
    }
    if !runs.is_empty() {
        ways.push(relaxed(&runs));
    }
    ways
}

/// Replace visible characters `range` of a field with `insert` styled `attr`.
pub(crate) fn edit(doc: &Doc, key: FieldKey, range: Range<usize>, insert: &str, attr: &Attr) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    let caret = Caret::Field(key, range.start + insert.chars().count());
    if doc.field_kind(key) == Some(FieldKind::Literal) {
        let src = doc.field_source(key);
        let bytes = byte_of(&src, range.start)..byte_of(&src, range.end);
        let new = format!("{}{}{}", &src[..bytes.start], insert, &src[bytes.end..]);
        return Change { text: doc.replace_field(key, &new), caret };
    }
    let mut want = rich.content.clone();
    want.splice(range.clone(), insert, attr);
    keep_wiki_target(&rich.content, &mut want, &range, insert, attr);
    let src = doc.field_source(key);
    let mut cands = splices(&rich, &src, &range, insert);
    let mut typed = range.start..range.start + insert.chars().count();
    let mut empties = rich.empties(&range, typed.len());
    if !doc.keeps_lead(key) {
        drop_lead(&mut want, &mut cands, &mut typed, &mut empties);
    }
    let at = typed.end;
    let want = want.normalized();
    let loose = typed_plain(&want, typed);
    let text = write_field(doc, key, &want, &empties, cands, Unwritable::As(&loose));
    // What is left may be an equation alone.
    let equation = want.attr.iter().any(|a| a.math.is_some());
    Change { caret: if equation { caret_beside(&text, key, at) } else { Caret::Field(key, at) }, text }
}

/// What Markdown drops at the start of a heading, a list item, a quote or a
/// table's cell.
pub(crate) const LEAD: [char; 2] = [' ', '\t'];

/// The note without visible characters `range` of a field. Pictures without a
/// description that are then alone get a line of their own, with the caret in
/// an empty one beside them.
pub(crate) fn delete(doc: &Doc, key: FieldKey, range: Range<usize>) -> Change {
    pictures_left(doc, key, &range).unwrap_or_else(|| edit(doc, key, range, "", &Attr::default()))
}

fn pictures_left(doc: &Doc, key: FieldKey, range: &Range<usize>) -> Option<Change> {
    let parts = doc.line(key.block)?;
    let rich = doc.rich(key);
    if rich.empty.is_empty() || range.is_empty() {
        return None;
    }
    let mut want = rich.content.slice(0..range.start.min(rich.len()));
    want.append(&rich.content.slice(range.end.min(rich.len())..rich.len()));
    let pictures = pictures_alone(parts.style, &want, &rich.empties(range, 0).kept)?;
    let line = &doc.blocks[key.block].range;
    let below = rich.empty.first().is_some_and(|(at, _)| *at <= range.start);
    let text = format!("{}{}{}", &doc.src[..line.start], beside(&pictures, below, doc.newline), &doc.src[line.end..]);
    Some(Change { text, caret: Caret::Field(FieldKey::body(key.block + usize::from(below)), 0) })
}

/// A line of pictures with an empty one below or above it.
fn beside(pictures: &str, below: bool, nl: &str) -> String {
    if below { format!("{pictures}{nl}") } else { format!("{nl}{pictures}") }
}

/// The line of pictures that is all a line of `style` comes to with the text
/// `want` and `kept`, if there are only pictures in it.
fn pictures_alone(style: LineStyle, want: &Content, kept: &[(usize, String)]) -> Option<String> {
    let blank = style == LineStyle::default()
        && !kept.is_empty()
        && want.text.trim().is_empty()
        && want.attr.iter().all(|a| a.link.is_none() && a.math.is_none() && !a.has(CODE));
    blank.then(|| kept.iter().map(|(_, src)| src.as_str()).collect::<String>()).filter(|line| pictures_line(line))
}

/// Take away the spaces a field would start with and not show: they'd only
/// pile up in the note. Those of code or a link do show.
fn drop_lead(want: &mut Content, cands: &mut [String], typed: &mut Range<usize>, empties: &mut Empties) {
    let bare = |(c, attr): &(char, &Attr)| LEAD.contains(c) && attr.link.is_none() && attr.math.is_none() && !attr.has(CODE);
    let lead = want.text.chars().zip(&want.attr).take_while(bare).count();
    // Nor are they at the start after a picture that shows nothing.
    let lead = empties.kept.first().map_or(lead, |(at, _)| lead.min(*at));
    if lead > 0 {
        want.splice(0..lead, "", &Attr::default());
        cands.iter_mut().for_each(|c| *c = c.trim_start_matches(LEAD).to_owned());
        *typed = typed.start.saturating_sub(lead)..typed.end.saturating_sub(lead);
        empties.kept.iter_mut().for_each(|(at, _)| *at = at.saturating_sub(lead));
    }
}

/// Field `key`'s word at visible characters `range` respelled as `word`,
/// with the caret after it. Only the letters that differ change, each new
/// letter taking the styles of the letter at its place in the old word (a
/// letter added at either end takes its neighbour's), so bold inside the
/// word and a link around it stay: `re**ci**eve` becomes `re**ce**ive`, and
/// `[worl](…)` becomes `[world](…)`.
pub(crate) fn respell(doc: &Doc, key: FieldKey, range: Range<usize>, word: &str) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    let old: String = rich.content.text.chars().skip(range.start).take(range.len()).collect();
    if range.is_empty() || doc.field_kind(key) == Some(FieldKind::Literal) {
        let attr = typing_attr(&rich.content, &range);
        return edit(doc, key, range, word, &attr);
    }
    let (part, with) = crate::spell::changed_part(&old, word);
    let with: Vec<char> = with.chars().collect();
    let (p, k) = (range.start + part.start, part.len().min(with.len()));
    // The old letter whose styles new letter `j` of the changed part takes.
    let from = |j: usize| match part.len() {
        0 if part.start > 0 => p - 1,
        0 => p,
        n => p + j.min(n - 1),
    };
    let mut want = rich.content.clone();
    let attrs: Vec<Attr> = (0..with.len()).map(|j| want.attr[from(j)].clone()).collect();
    let bytes = want.byte(p)..want.byte(p + part.len());
    want.text.replace_range(bytes, &with.iter().collect::<String>());
    want.attr.splice(p..p + part.len(), attrs);
    let want = want.normalized();
    // First try: each letter replaced where it is written, so the markup
    // between them stays put; extra letters go after the last one replaced
    // (or beside the word's neighbouring letter), missing ones are cut.
    let src = doc.field_source(key);
    let mut edits: Vec<(Range<usize>, String)> = (0..k).map(|j| (rich.src[p + j].clone(), with[j].to_string())).collect();
    if with.len() > k {
        let at = match k {
            0 if part.start > 0 => rich.src[p - 1].end,
            0 => rich.src[p].start,
            _ => rich.src[p + k - 1].end,
        };
        edits.push((at..at, with[k..].iter().collect()));
    }
    edits.extend((p + k..p + part.len()).map(|i| (rich.src[i].clone(), String::new())));
    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut letters = src.to_string();
    for (r, text) in edits {
        letters.replace_range(r, &text);
    }
    let mut cands = vec![letters];
    let new_part = p..p + with.len();
    cands.extend(splices(&rich, &src, &(p..p + part.len()), &with.iter().collect::<String>()));
    let empties = rich.empties(&(p..p + part.len()), with.len());
    let loose = typed_plain(&want, new_part);
    let caret = Caret::Field(key, range.start + word.chars().count());
    Change { text: write_field(doc, key, &want, &empties, cands, Unwritable::As(&loose)), caret }
}

/// A `|` typed into the text of a `[[note]]` link would make the text
/// before it the link's target. The link keeps leading to the same note
/// instead, with the typed text as its label: `[[note|label]]`.
fn keep_wiki_target(old: &Content, want: &mut Content, range: &Range<usize>, insert: &str, attr: &Attr) {
    if !insert.contains('|') || attr.link.as_deref() != Some(&Link::Wiki(None)) {
        return;
    }
    let Some(ext) = link_extent(old, range.start).filter(|e| old.attr[e.start].same_link(attr)) else { return };
    let target: String = old.text.chars().skip(ext.start).take(ext.len()).collect();
    if target.trim().is_empty() {
        return;
    }
    let named = Some(Rc::new(Link::Wiki(Some(target))));
    let end = (ext.end.max(range.end) - range.len() + insert.chars().count()).min(want.len());
    for a in &mut want.attr[ext.start.min(range.start)..end] {
        if a.same_link(attr) {
            a.link.clone_from(&named);
        }
    }
}

/// [`set_text`] for characters with equations among them, which have no
/// letters to change and stay: only what is between them is replaced.
fn set_text_between(doc: &Doc, key: FieldKey, range: Range<usize>, new: &str) -> Change {
    let old: Vec<char> = doc.rich(key).content.text.chars().skip(range.start).take(range.len()).collect();
    let same = Change { text: doc.src.clone(), caret: Caret::Field(key, range.end) };
    let news: Vec<&str> = new.split(crate::notes::math::PLACE).collect();
    let olds: Vec<usize> = old.split(|c| *c == crate::notes::math::PLACE).map(<[char]>::len).collect();
    if news.len() != olds.len() {
        return same;
    }
    let mut text = same.text;
    let mut end = range.end;
    // From the last, so that the others stay where they are.
    for (len, new) in olds.into_iter().zip(news).rev() {
        if len > 0 {
            text = set_text(&Doc::parse(&text), key, end - len..end, new).text;
        }
        end = end.saturating_sub(len + 1);
    }
    Change { text, caret: Caret::Field(key, range.start + new.chars().count()) }
}

/// Replace visible characters `range` with `new` one character for another,
/// each keeping its styles (a change of case). The user's Markdown changes
/// only where those characters are written. When the number of characters
/// changes (ß becomes SS), `new` is typed over the range instead.
pub(crate) fn set_text(doc: &Doc, key: FieldKey, range: Range<usize>, new: &str) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    if new.chars().count() != range.len() || doc.field_kind(key) == Some(FieldKind::Literal) {
        if rich.content.attr[range.clone()].iter().any(|a| a.math.is_some()) {
            return set_text_between(doc, key, range, new);
        }
        let attr = typing_attr(&rich.content, &range);
        return edit(doc, key, range, new, &attr);
    }
    let src = doc.field_source(key);
    let mut want = Content { text: String::with_capacity(rich.content.text.len()), attr: rich.content.attr.clone() };
    let mut cand = String::with_capacity(src.len());
    // The smallest change: each character swapped where it's written. One
    // written as an escape or entity leaves only the rewrite from `want`.
    let mut cands = Vec::new();
    let mut from = 0;
    let mut written = true;
    let mut replaced = new.chars();
    for (i, c) in rich.content.text.chars().enumerate() {
        let Some(n) = range.contains(&i).then(|| replaced.next()).flatten() else {
            want.text.push(c);
            continue;
        };
        want.text.push(n);
        let span = rich.src.get(i).cloned().unwrap_or_default();
        match (src.get(from..span.start), src.get(span.clone())) {
            (Some(gap), Some(s)) if written && s.chars().eq([c]) => {
                cand.push_str(gap);
                cand.push(n);
                from = span.end;
            }
            _ => written = false,
        }
    }
    if let Some(rest) = src.get(from..).filter(|_| written) {
        cand.push_str(rest);
        cands.push(cand);
    }
    let loose = typed_plain(&want, range.clone());
    Change { text: write_field(doc, key, &want, &rich.empties(&(0..0), 0), cands, Unwritable::As(&loose)), caret: Caret::Field(key, range.end) }
}

/// The styles text typed over visible characters `range` takes: those of the
/// character before the caret, or of the first replaced character (a replaced
/// link label stays a link).
pub(crate) fn typing_attr(c: &Content, range: &Range<usize>) -> Attr {
    if c.is_empty() || range.is_empty() || range.start >= c.len() {
        return c.inherit(range.start.min(c.len()));
    }
    let end = range.end.min(c.len());
    let mut a = c.attr[range.start].clone();
    // Text in place of an equation isn't one.
    a.math = None;
    if a.link.is_some() && !c.attr[range.start..end].iter().all(|x| x.same_link(&a)) {
        a.link = None;
        a.link_at = 0;
    }
    if !c.attr[range.start..end].iter().all(|x| x.has(CODE)) {
        a.marks &= !CODE;
    }
    a
}

/// Replace find matches (source byte ranges, in order, each covering only
/// visible text of one field) with `with` as text the reader sees: written
/// through the same edits as typing, so a `|` in a cell or a `*` in a line
/// stays a character. Returns the new note, for each match where its
/// replacement ends (`None` if the match no longer fit the note), and the
/// edits that made the new note (sorted, apart, on `text`).
pub(crate) fn replace_visible(text: &str, hits: &[Range<usize>], with: &str) -> (String, Vec<Option<usize>>, Vec<Edit>) {
    let doc = Doc::parse(text);
    let spots = place_matches(&doc, hits);
    replace_by_part(&doc, &spots, with).unwrap_or_else(|| replace_one_by_one(doc, &spots, with))
}

/// A field read once, to place many matches and carets in it.
struct Field {
    key: FieldKey,
    rich: Rich,
    /// Its source bytes in the note.
    range: Range<usize>,
    /// Each escaped pipe of a cell: where it is in the cell's source as
    /// [`Doc::field_source`] gives it, and in the note's (after its `\`),
    /// from the cell's start.
    pipes: Vec<(usize, usize)>,
}

impl Field {
    fn new(doc: &Doc, key: FieldKey) -> Self {
        let pipes = match doc.field_kind(key) {
            Some(FieldKind::Cell) => doc.field_source(key).match_indices('|').enumerate().map(|(j, (p, _))| (p, p + j + 1)).collect(),
            _ => Vec::new(),
        };
        let range = doc.field_range(key).unwrap_or_else(|| {
            let at = doc.blocks.get(key.block).map_or(doc.src.len(), |b| b.range.start);
            at..at
        });
        Field { key, rich: doc.rich(key), range, pipes }
    }

    /// The note's byte offset of byte `rel` of the field's source (as
    /// [`Doc::source_offset`]).
    fn note_offset(&self, rel: usize) -> usize {
        (self.range.start + rel + self.pipes.partition_point(|p| p.0 < rel)).min(self.range.end)
    }

    /// The caret position for the note's byte `at` (as [`Doc::locate`]).
    fn visible(&self, at: usize) -> usize {
        if at <= self.range.start {
            return 0;
        }
        let x = at.min(self.range.end) - self.range.start;
        let before = self.pipes.partition_point(|p| p.1 < x);
        // Between a pipe's `\` and the pipe is the pipe's place.
        let rel = if self.pipes.get(before).is_some_and(|p| p.1 == x) { x - 1 - before } else { x - before };
        self.rich.visible_at(rel)
    }

    /// The note's byte offset of caret position `at` (as [`Doc::offset`]).
    fn offset(&self, at: usize) -> usize {
        self.note_offset(self.rich.source_at(at))
    }
}

/// The field each match is in and its visible characters there (`None` for
/// one not inside one field), reading each field once.
fn place_matches(doc: &Doc, hits: &[Range<usize>]) -> Vec<Option<(FieldKey, Range<usize>)>> {
    let mut field: Option<Field> = None;
    hits.iter()
        .map(|h| {
            let key = doc.field_at(h.start).ok().filter(|&k| doc.field_at(h.end) == Ok(k))?;
            if field.as_ref().is_some_and(|f| f.key != key) {
                field = None;
            }
            let f = field.get_or_insert_with(|| Field::new(doc, key));
            let (a, b) = (f.visible(h.start), f.visible(h.end));
            // Part of an equation's source isn't text.
            let equation = |i: usize| f.rich.content.attr.get(i).is_some_and(|a| a.math.is_some());
            let part = |i: usize| f.note_offset(f.rich.src[i].start) < h.start || f.note_offset(f.rich.src[i].end) > h.end;
            if (a..b).any(|i| equation(i) && part(i)) {
                return None;
            }
            (a < b).then_some((key, a..b))
        })
        .collect()
}

/// A match to replace: its index among all matches, its field and its
/// visible characters there.
type Hit = (usize, FieldKey, Range<usize>);

/// A field with matches, each match's visible characters with the styles
/// its replacement takes.
type Cuts = (Field, Vec<(Range<usize>, Attr)>);

/// A match's edit rewrites only its own line, table row or code block, so
/// each of those is rewritten apart from the rest of the note (a table row
/// with the table's header) and the note is put together once. `None` when a
/// part doesn't read the same on its own.
fn replace_by_part(doc: &Doc, spots: &[Option<(FieldKey, Range<usize>)>], with: &str) -> Option<(String, Vec<Option<usize>>, Vec<Edit>)> {
    let mut groups: Vec<((usize, usize), Vec<usize>)> = Vec::new();
    for (i, spot) in spots.iter().enumerate() {
        let Some((key, _)) = spot else { continue };
        let row = if matches!(doc.blocks[key.block].kind, Kind::Table(_)) { key.row } else { 0 };
        match groups.last_mut() {
            Some((part, members)) if *part == (key.block, row) => members.push(i),
            _ => groups.push(((key.block, row), vec![i])),
        }
    }
    let mut ends = vec![None; spots.len()];
    let mut edits = Vec::with_capacity(groups.len());
    let mut shift = 0isize;
    for ((block, row), members) in groups {
        let part = Part::of(doc, block, row)?;
        let alone = Doc::parse(&part.text);
        let mut hits: Vec<Hit> = Vec::with_capacity(members.len());
        for &i in &members {
            let (key, r) = spots[i].as_ref()?;
            let k = FieldKey { block: 0, row: part.row, col: key.col };
            // A field's matches come together: it is compared once.
            let new_field = hits.last().is_none_or(|&(_, last, _)| last != k);
            if new_field && (alone.field_kind(k) != doc.field_kind(*key) || !alone.rich(k).content.same(&doc.rich(*key).content)) {
                return None;
            }
            hits.push((i, k, r.clone()));
        }
        let (now, placed, part_edits) = match replace_plainly(&alone, &hits, with) {
            Some(done) => done,
            None => replace_each(alone, &hits, with),
        };
        // Only the part's own line may change, never the header around it.
        let tail = part.text.len() - part.own.end;
        let new_end = now.src.len().checked_sub(tail)?;
        if new_end < part.own.start || now.src[..part.own.start] != part.text[..part.own.start] || now.src[new_end..] != part.text[part.own.end..] {
            return None;
        }
        let start = part.at.start.checked_add_signed(shift)?;
        for (i, at) in ends_in(&now, placed, with) {
            ends[i] = Some(start + at.checked_sub(part.own.start)?);
        }
        shift += (new_end - part.own.start) as isize - part.own.len() as isize;
        for e in part_edits {
            if e.range.start < part.own.start || e.range.end > part.own.end {
                return None;
            }
            let range = part.at.start + e.range.start - part.own.start..part.at.start + e.range.end - part.own.start;
            edits.push(Edit { range, text: e.text });
        }
    }
    Some((apply(&doc.src, &edits), ends, edits))
}

/// Each match replaced through the same edit as typing over it, last first,
/// reading the note again after each. Returns the new note, the matches
/// replaced (last first) and each one's own edit, on `doc`'s text.
fn replace_each(mut doc: Doc, hits: &[Hit], with: &str) -> (Doc, Vec<Hit>, Vec<Edit>) {
    let mut placed = Vec::new();
    let mut edits = Vec::new();
    for (i, key, r) in hits.iter().rev() {
        let rich = doc.rich(*key);
        if r.end > rich.len() {
            continue;
        }
        let attr = typing_attr(&rich.content, r);
        let change = edit(&doc, *key, r.clone(), with, &attr);
        placed.push((*i, *key, r.clone()));
        compose_edit(&mut edits, &doc.src, &change.text, match_source(&doc, &rich, *key, r));
        doc = Doc::parse(&change.text);
    }
    (doc, placed, edits)
}

/// Every match of a part replaced at once where it is written, and the
/// part read once more: when every field then shows what typing over each
/// match shows. Tried as typing tries them: the replacement as typed, then
/// with Markdown's characters escaped outside code, and a deletion also
/// with the markup right around the match. `None` when none reads so, for
/// [`replace_each`]. Returns as that does.
fn replace_plainly(doc: &Doc, hits: &[Hit], with: &str) -> Option<(Doc, Vec<Hit>, Vec<Edit>)> {
    struct Spot {
        /// The match's source bytes in the part.
        span: Range<usize>,
        /// Those and the markup right around them (a deletion's).
        wrapped: Range<usize>,
        /// Code, a web address or in one: written as typed.
        code: bool,
        cell: bool,
    }
    // Each field with matches, with each match's styles.
    let mut fields: Vec<Cuts> = Vec::new();
    let mut spots = Vec::with_capacity(hits.len());
    for (_, key, r) in hits {
        if fields.last().is_none_or(|(f, _)| f.key != *key) {
            fields.push((Field::new(doc, *key), Vec::new()));
        }
        let (field, cuts) = fields.last_mut()?;
        let rich = &field.rich;
        if r.is_empty() || r.end > rich.len() || cuts.last().is_some_and(|(last, _)| last.end > r.start) {
            return None;
        }
        let attr = typing_attr(&rich.content, r);
        // Typing `|` into a `[[note]]` link's text keeps its target.
        if with.contains('|') && matches!(attr.link.as_deref(), Some(Link::Wiki(_))) {
            return None;
        }
        let span = rich.span(r);
        let wrapped = match with.is_empty().then(|| (rich.hidden_ending_at(span.start), rich.hidden_starting_at(span.end))) {
            Some((Some(lo), Some(hi))) => lo..hi,
            _ => span.clone(),
        };
        let kind = doc.field_kind(*key);
        let in_note = |s: Range<usize>| field.note_offset(s.start)..field.note_offset(s.end);
        spots.push(Spot {
            span: in_note(span),
            wrapped: in_note(wrapped),
            code: kind == Some(FieldKind::Literal) || attr.has(CODE) || matches!(attr.link.as_deref(), Some(Link::Auto | Link::Bare)),
            cell: kind == Some(FieldKind::Cell),
        });
        cuts.push((r.clone(), attr));
    }
    let escaped = escape_text(with);
    let mut ways = vec![(false, false)];
    if escaped != with {
        ways.push((true, false));
    }
    if spots.iter().any(|s| s.wrapped != s.span) {
        ways.push((false, true));
    }
    for (escape, unwrap) in ways {
        let edits: Vec<Edit> = spots
            .iter()
            .map(|s| {
                let text = if escape && !s.code { escaped.as_str() } else { with };
                let range = if unwrap { s.wrapped.clone() } else { s.span.clone() };
                Edit { range, text: if s.cell { encode_cell(text) } else { text.to_owned() } }
            })
            .collect();
        if edits.windows(2).any(|w| w[0].range.end > w[1].range.start) {
            continue;
        }
        let new = Doc::parse(&apply(&doc.src, &edits));
        if reads_replaced(doc, &new, &fields, with) {
            // The same text put back is no edit: a drop there stays.
            let changed = edits.into_iter().filter(|e| doc.src[e.range.clone()] != e.text).collect();
            return Some((new, hits.iter().rev().cloned().collect(), changed));
        }
    }
    None
}

/// Whether `new` has the blocks `old` has, each field showing what it did
/// with the visible characters `fields` list replaced by `with` in their
/// styles, and each line passing what typing asks of a line.
fn reads_replaced(old: &Doc, new: &Doc, fields: &[Cuts], with: &str) -> bool {
    if old.blocks.len() != new.blocks.len() {
        return false;
    }
    // What a field should show, and how many empty links it may have.
    let wanted = |key: FieldKey| match fields.iter().find(|(f, _)| f.key == key) {
        Some((f, cuts)) => (spliced(&f.rich.content, cuts, with), f.rich.empty.len()),
        None => {
            let was = old.rich(key);
            (was.content, was.empty.len())
        }
    };
    let shows = |key: FieldKey| {
        let (want, empty_links) = wanted(key);
        let now = new.rich(key);
        now.empty.len() <= empty_links && now.content.same(&want)
    };
    old.blocks.iter().zip(&new.blocks).enumerate().all(|(block, (a, b))| match (&a.kind, &b.kind) {
        (Kind::Text(parts), Kind::Text(_)) => {
            let (want, empty_links) = wanted(FieldKey::body(block));
            line_reads_as(&new.src[b.range.clone()], parts.style, &want, empty_links)
        }
        (Kind::Code(_), Kind::Code(_)) | (Kind::Raw, Kind::Raw) => shows(FieldKey::body(block)),
        (Kind::Rule, Kind::Rule) | (Kind::Image, Kind::Image) | (Kind::Equation(_), Kind::Equation(_)) => true,
        (Kind::Table(x), Kind::Table(y)) => {
            x.cols == y.cols
                && x.rows.len() == y.rows.len()
                && x.rows.iter().zip(&y.rows).all(|(p, q)| p.cells.len() == q.cells.len())
                && (0..x.rows.len()).all(|row| (0..x.cols).all(|col| shows(FieldKey { block, row, col })))
        }
        _ => false,
    })
}

/// `content` with each of `cuts` (visible characters, in order, apart)
/// replaced by `with` in the styles given, in one pass.
fn spliced(content: &Content, cuts: &[(Range<usize>, Attr)], with: &str) -> Content {
    let n = with.chars().count();
    let mut out = Content { text: String::with_capacity(content.text.len()), attr: Vec::with_capacity(content.len()) };
    let mut rest = content.text.chars().zip(&content.attr);
    let mut at = 0;
    for (r, attr) in cuts {
        for (c, a) in rest.by_ref().take(r.start - at) {
            out.text.push(c);
            out.attr.push(a.clone());
        }
        rest.by_ref().take(r.len()).for_each(drop);
        out.text.push_str(with);
        out.attr.extend(std::iter::repeat_n(attr.clone(), n));
        at = r.end;
    }
    for (c, a) in rest {
        out.text.push(c);
        out.attr.push(a.clone());
    }
    out.normalized()
}

/// A line, table row or code block of a note, as a note of its own: a row
/// comes with its table's header and separator row.
struct Part {
    text: String,
    /// The bytes of `text` that are the part itself.
    own: Range<usize>,
    /// Where the part is in the note.
    at: Range<usize>,
    /// Its row in `text` (a table's body row is row 1).
    row: usize,
}

impl Part {
    fn of(doc: &Doc, block: usize, row: usize) -> Option<Self> {
        let b = doc.blocks.get(block)?;
        let Kind::Table(t) = &b.kind else {
            let text = doc.src.get(b.range.clone())?.to_owned();
            return Some(Part { own: 0..text.len(), text, at: b.range.clone(), row: 0 });
        };
        let head = t.rows.first()?.line.clone();
        let sep = head.end + doc.src.get(head.end..)?.find('\n')? + 1;
        let sep_end = sep + doc.src[sep..].find('\n').unwrap_or(doc.src.len() - sep);
        if row == 0 {
            let end = if doc.src[..sep_end].ends_with('\r') { sep_end - 1 } else { sep_end };
            let text = doc.src[head.start..end].to_owned();
            return Some(Part { text, own: 0..head.len(), at: head, row: 0 });
        }
        let line = t.rows.get(row)?.line.clone();
        let lead = doc.src.get(head.start..(sep_end + 1).min(line.start))?;
        let text = format!("{lead}{}", &doc.src[line.clone()]);
        Some(Part { own: lead.len()..text.len(), text, at: line, row: 1 })
    }
}

/// The bytes where `old` and `new` differ: what lies between their common
/// start and end, in each.
fn differing(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
    let mut start = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(start) {
        start -= 1;
    }
    let room = old.len().min(new.len()) - start;
    let mut same_end = old.bytes().rev().zip(new.bytes().rev()).take(room).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(old.len() - same_end) || !new.is_char_boundary(new.len() - same_end) {
        same_end -= 1;
    }
    (start..old.len() - same_end, start..new.len() - same_end)
}

/// Each match replaced in the whole note, last first, reading the note
/// again after each: for parts that don't read the same on their own.
fn replace_one_by_one(doc: Doc, spots: &[Option<(FieldKey, Range<usize>)>], with: &str) -> (String, Vec<Option<usize>>, Vec<Edit>) {
    let hits: Vec<Hit> = spots.iter().enumerate().filter_map(|(i, s)| s.clone().map(|(k, r)| (i, k, r))).collect();
    let (doc, placed, edits) = replace_each(doc, &hits, with);
    let mut ends = vec![None; spots.len()];
    for (i, at) in ends_in(&doc, placed, with) {
        ends[i] = Some(at);
    }
    (doc.src, ends, edits)
}

/// The source bytes of visible characters `r` of field `key`.
fn match_source(doc: &Doc, rich: &Rich, key: FieldKey, r: &Range<usize>) -> Range<usize> {
    match (rich.src.get(r.start), r.end.checked_sub(1).and_then(|last| rich.src.get(last))) {
        (Some(a), Some(z)) => doc.source_offset(key, a.start)..doc.source_offset(key, z.end),
        _ => 0..0,
    }
}

/// Where each replacement ends among the visible characters of its field
/// once all are made. `placed`: the matches replaced, last first; one
/// replaced before another in its field moves it by how much it grew.
fn replaced_ends(placed: Vec<Hit>, with: &str) -> Vec<(usize, FieldKey, usize)> {
    let n = with.chars().count();
    let mut out = Vec::with_capacity(placed.len());
    let mut field = None;
    let mut grew = 0isize;
    for (i, key, r) in placed.into_iter().rev() {
        if field != Some(key) {
            (field, grew) = (Some(key), 0);
        }
        out.push((i, key, (r.start + n).saturating_add_signed(grew)));
        grew += n as isize - r.len() as isize;
    }
    out
}

/// Where each replacement ends in `doc`, the note they made (`placed` as
/// [`replaced_ends`] takes it), reading each field once.
fn ends_in(doc: &Doc, placed: Vec<Hit>, with: &str) -> Vec<(usize, usize)> {
    let mut field: Option<Field> = None;
    replaced_ends(placed, with)
        .into_iter()
        .map(|(i, key, at)| {
            if field.as_ref().is_some_and(|f| f.key != key) {
                field = None;
            }
            (i, field.get_or_insert_with(|| Field::new(doc, key)).offset(at))
        })
        .collect()
}

/// The bytes of `old` a match's replacement changed, and what they became
/// in `new`: its own source `cover` when the rest is as it was, otherwise
/// all that differs, `cover` included. (A drop at the end of a match then
/// goes after the replacement, never inside it.)
fn match_change(old: &str, new: &str, cover: Range<usize>) -> (Range<usize>, Range<usize>) {
    let tail = old.len().saturating_sub(cover.end);
    let kept = cover.end <= old.len()
        && new.len() >= cover.start + tail
        && old.get(..cover.start) == new.get(..cover.start)
        && old.get(cover.end..) == new.get(new.len() - tail..);
    if kept {
        return (cover.clone(), cover.start..new.len() - tail);
    }
    let (changed, into) = differing(old, new);
    let start = changed.start.min(cover.start);
    let end = changed.end.max(cover.end.min(old.len()));
    // After `changed.end` the two are the same.
    (start..end, start..into.end + (end - changed.end))
}

/// The parts of `old` a match's replacement changed, each with what it
/// became in `new`: as [`match_change`] gives them, except that when the
/// lines stay as many (a code block's fences grown), each changed line is a
/// part of its own, so a drop in a line between them keeps its place.
fn match_changes(old: &str, new: &str, cover: Range<usize>) -> Vec<(Range<usize>, Range<usize>)> {
    let one = match_change(old, new, cover.clone());
    let (was, now) = (&old[one.0.clone()], &new[one.1.clone()]);
    let breaks = was.matches('\n').count();
    if breaks == 0 || breaks != now.matches('\n').count() {
        return vec![one];
    }
    let mut parts = Vec::new();
    let (mut at, mut into) = (one.0.start, one.1.start);
    for (x, y) in was.split('\n').zip(now.split('\n')) {
        if x != y {
            let line = at..at + x.len();
            let (c, i) = if line.start <= cover.start && cover.end <= line.end {
                match_change(x, y, cover.start - at..cover.end - at)
            } else {
                differing(x, y)
            };
            parts.push((c.start + at..c.end + at, i.start + into..i.end + into));
        }
        at += x.len() + 1;
        into += y.len() + 1;
    }
    parts
}

/// Add a match's replacement (`old` to `new`, around its source `cover`) to
/// `edits`, which made `old` from an earlier text: the edits stay sorted,
/// apart and on that earlier text, merging only where they meet. A part
/// left as it was (the same text put back) is no edit.
fn compose_edit(edits: &mut Vec<Edit>, old: &str, new: &str, cover: Range<usize>) {
    let parts = match_changes(old, new, cover);
    if let [(changed, into)] = &parts[..] {
        compose_part(edits, old, new, changed.clone(), into.end);
        return;
    }
    // Each part made in turn, last first, so those before it keep their place.
    let mut text = old.to_owned();
    for (changed, into) in parts.into_iter().rev() {
        let next = format!("{}{}{}", &text[..changed.start], &new[into.clone()], &text[changed.end..]);
        compose_part(edits, &text, &next, changed.clone(), changed.start + into.len());
        text = next;
    }
}

/// [`compose_edit`] for one part: bytes `changed` of `old` became
/// `changed.start..new_end` of `new`, the rest of the two the same.
fn compose_part(edits: &mut Vec<Edit>, old: &str, new: &str, changed: Range<usize>, new_end: usize) {
    let (start, end) = (changed.start, changed.end);
    if old.get(start..end) == new.get(start..new_end) {
        return;
    }
    // Each edit's place in `old`, and how far `old` is shifted from the
    // earlier text before it.
    let mut shift = 0isize;
    let mut first = None;
    let mut last = None;
    let mut insert_at = edits.len();
    for (i, e) in edits.iter().enumerate() {
        let at = e.range.start.saturating_add_signed(shift);
        let after = shift + e.text.len() as isize - e.range.len() as isize;
        // Edits that only touch stay two: a drop between them keeps its place.
        if at >= end {
            insert_at = i;
            if first.is_none() {
                first = Some((i, shift, at));
            }
            break;
        }
        if at + e.text.len() > start {
            first.get_or_insert((i, shift, at));
            last = Some((i, after, at + e.text.len()));
        }
        shift = after;
    }
    match (first, last) {
        (Some((lo, shift_lo, at_lo)), Some((hi, shift_hi, end_hi))) => {
            let from = start.min(at_lo);
            let to = end.max(end_hi);
            let range_start = if start < at_lo { start.saturating_add_signed(-shift_lo) } else { edits[lo].range.start };
            let range_end = if end > end_hi { end.saturating_add_signed(-shift_hi) } else { edits[hi].range.end };
            let text = new[from..to - end + new_end].to_owned();
            edits.splice(lo..=hi, [Edit { range: range_start..range_end, text }]);
        }
        _ => {
            let range = start.saturating_add_signed(-shift)..end.saturating_add_signed(-shift);
            edits.insert(insert_at, Edit { range, text: new[start..new_end].to_owned() });
        }
    }
}

/// Add or remove `mark` on visible characters `range`.
pub(crate) fn set_mark(doc: &Doc, key: FieldKey, range: Range<usize>, mark: u8, on: bool) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    let mut want = rich.content.clone();
    want.attr[range.clone()].iter_mut().for_each(|a| a.set(mark, on));
    let want = want.normalized();
    let mut cands = Vec::new();
    if on && !range.is_empty() {
        // The smallest change: markers around the selection's source.
        let src = doc.field_source(key);
        let span = rich.span(&range);
        let delim = match mark {
            BOLD => "**",
            ITALIC => "*",
            STRIKE => "~~",
            MARK => "==",
            _ => "`",
        };
        cands.push(format!("{}{delim}{}{delim}{}", &src[..span.start], &src[span.clone()], &src[span.end..]));
    }
    Change { text: write_field(doc, key, &want, &rich.empties(&(0..0), 0), cands, Unwritable::Keep), caret: Caret::Field(key, range.end) }
}

/// Put an equation in place of visible characters `range`, or take one away
/// when `tex` (as [`dollars::tidy`] gives it) is empty.
pub(crate) fn set_equation(doc: &Doc, key: FieldKey, range: Range<usize>, tex: &str, display: bool) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    if tex.is_empty() || doc.field_kind(key) == Some(FieldKind::Literal) {
        return delete(doc, key, range);
    }
    let marks = rich.content.attr.get(range.start).map_or_else(|| rich.content.inherit(range.start), Attr::clone).marks & EMPHASIS;
    let attr = Attr { marks, ..Attr::equation(tex, display) };
    let mut want = rich.content.clone();
    want.splice(range.clone(), &PLACE.to_string(), &attr);
    let want = want.normalized();
    let src = doc.field_source(key);
    let near = |i: Option<usize>| i.and_then(|i| rich.content.text.chars().nth(i));
    let tex = in_cell(doc, key, tex);
    let written = dollars::write(&tex, display, near(range.start.checked_sub(1)), near(Some(range.end)));
    let at = if range.is_empty() { rich.source_at(range.start)..rich.source_at(range.start) } else { rich.span(&range) };
    let cands = vec![format!("{}{written}{}", &src[..at.start], &src[at.end..])];
    let empties = rich.empties(&range, 1);
    let loose = typed_plain(&want, range.start..range.start + 1);
    let text = write_field(doc, key, &want, &empties, cands, Unwritable::As(&loose));
    Change { caret: caret_beside(&text, key, range.start + 1), text }
}

/// Caret position `at` of field `key`, or its block when an equation that is
/// all its line has makes it one.
fn caret_beside(text: &str, key: FieldKey, at: usize) -> Caret {
    if text.contains("$$") && matches!(Doc::parse(text).blocks.get(key.block).map(|b| &b.kind), Some(Kind::Equation(_))) {
        Caret::Block(key.block)
    } else {
        Caret::Field(key, at)
    }
}

/// `tex` as field `key` can have it: a table's cell ends at a pipe that a
/// backslash is before.
fn in_cell<'a>(doc: &Doc, key: FieldKey, tex: &'a str) -> Cow<'a, str> {
    if doc.field_kind(key) == Some(FieldKind::Cell) && tex.contains("\\|") {
        Cow::Owned(tex.replace("\\|", "\\Vert "))
    } else {
        Cow::Borrowed(tex)
    }
}

/// `want` with its equations as a cell can have them.
fn cell_equations(want: &Content) -> Cow<'_, Content> {
    if !want.attr.iter().any(|a| a.math.as_ref().is_some_and(|m| m.tex.contains("\\|"))) {
        return Cow::Borrowed(want);
    }
    let mut want = want.clone();
    for a in &mut want.attr {
        if let Some(m) = a.math.as_ref().filter(|m| m.tex.contains("\\|")) {
            a.math = Some(Rc::new(Math { tex: m.tex.replace("\\|", "\\Vert "), display: m.display }));
        }
    }
    Cow::Owned(want)
}

/// Link visible characters `range` to `link`, or remove their link. With an
/// empty range, `label` is inserted as the link's text.
pub(crate) fn set_link(doc: &Doc, key: FieldKey, range: Range<usize>, link: Option<Link>, label: &str) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    let mut want = rich.content.clone();
    let link_at = if link.is_some() { NEW_LINK } else { 0 };
    let link = link.map(Rc::new);
    let mut empties = rich.empties(&(0..0), 0);
    let mut end = range.end;
    if range.is_empty() {
        let mut attr = want.inherit(range.start);
        attr.marks &= !CODE;
        attr.link.clone_from(&link);
        attr.link_at = link_at;
        want.splice(range.clone(), label, &attr);
        end = range.start + label.chars().count();
        empties = rich.empties(&range, end - range.start);
    } else {
        for a in &mut want.attr[range.clone()] {
            a.link.clone_from(&link);
            a.link_at = link_at;
            a.marks &= !CODE;
        }
    }
    let want = want.normalized();
    Change { text: write_field(doc, key, &want, &empties, Vec::new(), Unwritable::Keep), caret: Caret::Field(key, end) }
}

/// The visible characters of the link around caret position `at`.
pub(crate) fn link_extent(c: &Content, at: usize) -> Option<Range<usize>> {
    let linked = |i: usize| c.attr.get(i).filter(|a| a.link.is_some());
    let probe = if linked(at).is_some() { at } else { at.checked_sub(1).filter(|&i| linked(i).is_some())? };
    let link = &c.attr[probe];
    let mut start = probe;
    while start > 0 && c.attr[start - 1].same_link(link) {
        start -= 1;
    }
    let mut end = probe + 1;
    while end < c.len() && c.attr[end].same_link(link) {
        end += 1;
    }
    Some(start..end)
}

/// What a copy of visible characters `range` of a field puts on the
/// clipboard: plain text, or Markdown when it has styles, links or pictures.
/// With whether it is Markdown.
pub(crate) fn copy_text(doc: &Doc, key: FieldKey, range: Range<usize>) -> (String, bool) {
    // Cutting leaves the links and pictures without text at its ends.
    let more = doc.rich(key).empties_in(range.start + 1..range.end, 1);
    copy_with(doc, key, range, &more)
}

/// What a copy of the whole cell `key` puts on the clipboard.
fn copy_cell(doc: &Doc, key: FieldKey) -> String {
    let rich = doc.rich(key);
    copy_with(doc, key, 0..rich.len(), &rich.empties_in(0..usize::MAX, 0)).0
}

/// [`copy_text`] with the links and pictures without text `more`.
fn copy_with(doc: &Doc, key: FieldKey, range: Range<usize>, more: &[(usize, String)]) -> (String, bool) {
    let part = doc.rich(key).content.slice(range);
    if doc.field_kind(key) != Some(FieldKind::Literal) && (part.styled() || !more.is_empty()) {
        (copied(&part.normalized(), more), true)
    } else {
        (part.text, false)
    }
}

/// Part of a line or cell as Markdown, whatever it has.
pub(crate) fn copy_markdown(doc: &Doc, key: FieldKey, range: Range<usize>) -> String {
    let rich = doc.rich(key);
    copied(&rich.content.slice(range.clone()).normalized(), &rich.empties_in(range.start + 1..range.end, 1))
}

/// Markdown of `part` with `more`, its links and pictures without text.
fn copied(part: &Content, more: &[(usize, String)]) -> String {
    let empties = Empties::just(more.to_vec());
    let text = markdown_with(part, more);
    let reads = |text: &str| Some(parse_inline(text)).is_some_and(|r| empties.fit(&r) && r.content.same(part));
    let apart = |all| addresses_apart(part, &empties, all).filter(|text| reads(text));
    if reads(&text) { text } else { apart(false).or_else(|| apart(true)).unwrap_or(text) }
}

/// Whether Markdown `s` is only text, which reads as it is.
pub(crate) fn unstyled(s: &str) -> bool {
    let c = parse_inline(s).content;
    c.text == s && c.attr.iter().all(|a| a.marks == 0 && a.link.as_deref().is_none_or(|l| *l == Link::Bare))
}

/// Insert pasted Markdown at the caret (replacing `range`).
pub(crate) fn paste(doc: &Doc, key: FieldKey, range: Range<usize>, pasted: &str) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    let src = doc.field_source(key);
    let span = if range.is_empty() {
        let p = rich.source_at(range.start);
        p..p
    } else {
        rich.span(&range)
    };
    match doc.field_kind(key) {
        Some(FieldKind::Cell) => {
            // A cell's source has its pipes decoded: `a\|b` pasted is `a|b`,
            // as it reads, and is escaped once when written.
            let flat = pasted.replace("\r\n", " ").replace(['\r', '\n'], " ");
            let flat = decode_pipes(&flat);
            let (new, end) = joined(&src[..span.start], &flat, &src[span.end..], &rich.content, &range);
            // A pipe after a lone backslash that is text (in code) would end
            // the cell however it's written: the pasted text is typed
            // instead, as Markdown a cell can't hold is.
            if cell_spans(&format!("|{}|", encode_cell(&new))).len() != 1 {
                return edit(doc, key, range.clone(), &flat, &typing_attr(&rich.content, &range));
            }
            let at = parse_inline(&new).visible_at(end);
            Change { text: doc.replace_field(key, &new), caret: Caret::Field(key, at) }
        }
        Some(kind) => {
            let pasted = lines::with_newlines(pasted, doc.newline);
            let start = doc.field_range(key).map_or(0, |r| r.start);
            let (new, end) = if kind == FieldKind::Literal {
                (format!("{}{}{}", &src[..span.start], pasted, &src[span.end..]), span.start + pasted.len())
            } else {
                joined(&src[..span.start], &pasted, &src[span.end..], &rich.content, &range)
            };
            Change { text: doc.replace_field(key, &new), caret: Caret::Source(start + end) }
        }
        None => Change { text: doc.src.clone(), caret: Caret::Source(0) },
    }
}

/// Markdown `pasted` between `before` and `after`, each still reading as it
/// did (`was`, the pasted text going over its visible characters `range`).
/// A lone backslash ending one can escape the next one's first character;
/// it gets a backslash of its own where that would change what the text
/// around the paste shows (never in code, where backslashes are text).
/// With where `pasted` ends.
fn joined(before: &str, pasted: &str, after: &str, was: &Content, range: &Range<usize>) -> (String, usize) {
    let lone = |s: &str| s.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1;
    let escapable = |s: &str| s.chars().next().is_some_and(|c| c.is_ascii_punctuation());
    let join = |escape_before: bool, escape_after: bool| {
        let mut out = String::with_capacity(before.len() + pasted.len() + after.len() + 2);
        out.push_str(before);
        if escape_before {
            out.push('\\');
        }
        out.push_str(pasted);
        if escape_after {
            out.push('\\');
        }
        let end = out.len();
        out.push_str(after);
        (out, end)
    };
    let tail = was.len().saturating_sub(range.end);
    // Whether the text before / after the paste still shows as it did.
    let keeps_before = |s: &str| {
        let now = parse_inline(s).content;
        now.len() >= range.start && now.slice(0..range.start).same(&was.slice(0..range.start))
    };
    let keeps_after = |s: &str| {
        let now = parse_inline(s).content;
        now.len() >= tail && now.slice(now.len() - tail..now.len()).same(&was.slice(range.end..was.len()))
    };
    let escape_before =
        lone(before) && (escapable(pasted) || pasted.is_empty() && escapable(after)) && !keeps_before(&join(false, false).0);
    let escape_after = lone(pasted) && escapable(after) && !keeps_after(&join(escape_before, false).0);
    join(escape_before, escape_after)
}

/// The line `style` gives a line holding `content` (candidates first).
fn render_line(style: LineStyle, number: usize, keep_prefix: Option<&str>, want: &Content, kept: Vec<(usize, String)>, cands: Vec<String>) -> String {
    if let Some(pictures) = pictures_alone(style, want, &kept) {
        return pictures;
    }
    let empties = Empties::just(kept);
    let prefix = keep_prefix.map_or_else(|| line_prefix(style, number), str::to_owned);
    line_with(&prefix, "", style, want, &empties, &cands).unwrap_or_else(|| line_text(&prefix, "", style, want, &empties, &cands))
}

/// The number on a numbered list line.
pub(crate) fn list_number(line: &str) -> Option<usize> {
    let body = line.trim_start();
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    body[..digits].parse().ok()
}

/// Enter at visible position `at` of a text line (after deleting `sel`):
/// split it, continuing a list; an empty list item stops the list.
pub(crate) fn split(doc: &Doc, key: FieldKey, sel: Range<usize>, continue_lists: bool) -> Change {
    // Delete the selection first, then split the result.
    if !sel.is_empty() {
        if let Some(left) = pictures_left(doc, key, &sel) {
            // With an empty line already.
            return left;
        }
        let left = edit(doc, key, sel.clone(), "", &Attr::default());
        return split(&Doc::parse(&left.text), key, sel.start..sel.start, continue_lists);
    }
    let at = sel.start;
    let b = &doc.blocks[key.block];
    let Kind::Text(parts) = &b.kind else {
        return Change { text: doc.src.clone(), caret: Caret::Field(key, at) };
    };
    let rich = doc.rich(key);
    let style = parts.style;
    let line = &doc.src[b.range.clone()];
    let src = doc.field_source(key);
    let n = rich.len();
    let nl = doc.newline;
    let before = &doc.src[..b.range.start];
    let after = &doc.src[b.range.end..];
    let prefix = &doc.src[b.range.start..parts.content.start];
    let suffix = &doc.src[parts.content.end..b.range.end];
    let next_key = FieldKey::body(key.block + 1);

    if style.list.is_some() && n == 0 && rich.empty.is_empty() {
        // An empty item goes a level out; an outermost one ends the list.
        let caret = Caret::Field(key, 0);
        if continue_lists {
            let mut text = doc.src.clone();
            let at = text[..b.range.start].chars().count();
            if lists::step_out(&mut text, at).is_some() {
                return Change { text, caret };
            }
        }
        return if continue_lists {
            Change { text: format!("{before}{after}"), caret }
        } else {
            Change { text: format!("{before}{line}{nl}{after}"), caret: Caret::Field(next_key, 0) }
        };
    }
    let plain = style == LineStyle::default();
    if plain && at == n {
        let t = rich.content.text.trim();
        if matches!(t, "---" | "***" | "___") {
            return Change { text: format!("{before}---{nl}{after}"), caret: Caret::Field(next_key, 0) };
        }
        if t == "$$" && dollars::enabled() {
            return Change { text: format!("{before}$${nl}{nl}$${after}"), caret: Caret::Block(key.block) };
        }
        if let Some(lang) = t.strip_prefix("```").filter(|l| !l.contains('`')) {
            let fence = format!("```{}", lang.trim());
            return Change { text: format!("{before}{fence}{nl}{nl}```{after}"), caret: Caret::Field(FieldKey::body(key.block), 0) };
        }
    }
    if style.heading > 0 && style.list.is_none() && at == 0 && n > 0 {
        // Enter at the start of a heading adds an empty line above it.
        return Change { text: format!("{before}{nl}{line}{after}"), caret: Caret::Field(next_key, 0) };
    }
    let left = rich.content.slice(0..at);
    let mut right = rich.content.slice(at..n);
    let gap = rich.gap(at);
    // Links and pictures without text at the line's end stay there.
    let upto = if at == n { usize::MAX } else { at };
    let left_src = render_line(style, 0, Some(prefix), &left, rich.empties_in(0..upto, 0), gap.iter().map(|&p| src[..p].to_owned()).collect());
    // A heading keeps its closing hashes on the first line.
    let left_line = if suffix.is_empty() { left_src } else { format!("{left_src}{suffix}") };
    let mut next = style;
    next.checked = false;
    if !continue_lists {
        next.list = None;
        next.indent = 0;
    }
    if style.heading > 0 && at == n {
        next.heading = 0;
    }
    let number = list_number(prefix).map_or(1, |k| k.saturating_add(1));
    let mut right_cands: Vec<String> = gap.iter().map(|&p| src[p..].to_owned()).collect();
    let kept = continued_prefix(prefix, style, next, number);
    let mut empties = Empties::just(rich.empties_in(upto..usize::MAX, 0));
    if next != LineStyle::default() {
        drop_lead(&mut right, &mut right_cands, &mut (0..0), &mut empties);
    }
    let right_line = render_line(next, number, kept.as_deref(), &right, empties.kept, right_cands);
    let mut text = format!("{before}{left_line}{nl}{right_line}{after}");
    if next.list == Some(List::Number) {
        text = renumber(&text, doc.line_index(b.range.start) + 1);
    }
    Change { text, caret: Caret::Field(next_key, 0) }
}

/// The marker for the line after a list item, written like the item's own
/// (`*` bullets stay `*`, `3)` continues as `4)`).
fn continued_prefix(prefix: &str, style: LineStyle, next: LineStyle, number: usize) -> Option<String> {
    if style.heading > 0 || next.heading > 0 || next.list != style.list || next.indent != style.indent {
        return None;
    }
    let indent = &prefix[..style.indent.min(prefix.len())];
    let body = &prefix[indent.len()..];
    match style.list? {
        List::Bullet | List::Quote => Some(prefix.to_owned()),
        List::Task => Some(format!("{indent}{}[ ] ", &body[..body.find('[')?])),
        List::Number => {
            let digits = body.bytes().take_while(u8::is_ascii_digit).count();
            let delim = body[digits..].chars().next()?;
            Some(format!("{indent}{number}{delim} "))
        }
    }
}

/// Number the numbered items after line `from` (same nesting) one up from
/// the item on that line, stopping where the list ends.
pub(crate) fn renumber(text: &str, from: usize) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let Some(first) = lines.get(from) else { return text.to_owned() };
    let s = classify(first.trim_end_matches(['\r', '\n']));
    if s.kind.list() != Some(List::Number) {
        return text.to_owned();
    }
    let indent = s.indent;
    let Some(mut number) = list_number(first) else { return text.to_owned() };
    let mut out: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    for line in out.iter_mut().skip(from + 1) {
        let body = line.trim_end_matches(['\r', '\n']);
        let s = classify(body);
        if s.indent > indent && s.kind.list().is_some() {
            continue;
        }
        if s.indent != indent || s.kind.list() != Some(List::Number) {
            break;
        }
        number = number.saturating_add(1);
        let digits = body[s.indent..].bytes().take_while(u8::is_ascii_digit).count();
        line.replace_range(s.indent..s.indent + digits, &number.to_string());
    }
    out.concat()
}

/// What Backspace at the start of a text line does.
pub(crate) enum Back {
    Edit(Change),
    /// Move the caret (into a table or code block, or onto an image).
    Move(Caret),
    Nothing,
}

/// Backspace at the start of a text line: a heading or list marker goes
/// first; then the line joins the one above.
pub(crate) fn backspace_at_start(doc: &Doc, block: usize) -> Back {
    let key = FieldKey::body(block);
    let Some(parts) = doc.line(block) else { return Back::Nothing };
    let rich = doc.rich(key);
    let b = &doc.blocks[block];
    if parts.style != LineStyle::default() {
        let src = doc.field_source(key).into_owned();
        let line = render_line(LineStyle::default(), 0, Some(""), &rich.content, rich.empties_in(0..usize::MAX, 0), vec![src]);
        let text = format!("{}{}{}", &doc.src[..b.range.start], line, &doc.src[b.range.end..]);
        let text = renumber(&text, doc.line_index(b.range.start).saturating_sub(1));
        return Back::Edit(Change { text, caret: Caret::Field(key, 0) });
    }
    let Some(prev) = block.checked_sub(1) else { return Back::Nothing };
    join(doc, prev, block)
}

/// Delete at the end of a text line: the next line joins it.
pub(crate) fn delete_at_end(doc: &Doc, block: usize) -> Back {
    if block + 1 >= doc.blocks.len() || doc.line(block).is_none() {
        return Back::Nothing;
    }
    join(doc, block, block + 1)
}

/// Join text line `lower` onto block `upper` (the block above it).
fn join(doc: &Doc, upper: usize, lower: usize) -> Back {
    let up = &doc.blocks[upper];
    let low = &doc.blocks[lower];
    if doc.line(lower).is_none() {
        return match &low.kind {
            Kind::Rule | Kind::Image | Kind::Equation(_) => Back::Move(Caret::Block(lower)),
            _ => Back::Nothing,
        };
    }
    match &up.kind {
        Kind::Text(up_parts) => {
            let up_key = FieldKey::body(upper);
            let low_key = FieldKey::body(lower);
            let up_rich = doc.rich(up_key);
            let low_rich = doc.rich(low_key);
            let start = up.range.start;
            if up_rich.len() == 0 && up_rich.empty.is_empty() && up_parts.style == LineStyle::default() {
                // An empty line above simply goes away.
                let text = format!("{}{}", &doc.src[..start], &doc.src[low.range.start..]);
                return Back::Edit(Change { text, caret: Caret::Field(up_key, 0) });
            }
            let mut want = up_rich.content.clone();
            let at = want.len();
            want.append(&low_rich.content);
            let prefix = &doc.src[start..up_parts.content.start];
            let suffix = &doc.src[up_parts.content.end..up.range.end];
            let raw = format!("{}{}", doc.field_source(up_key), doc.field_source(low_key));
            let cands = [raw];
            let mut kept = up_rich.empties_in(0..usize::MAX, 0);
            kept.extend(low_rich.empties_in(0..usize::MAX, at));
            let empties = Empties::just(kept);
            let line = line_with(prefix, suffix, up_parts.style, &want, &empties, &cands)
                .unwrap_or_else(|| line_text(prefix, suffix, up_parts.style, &want, &empties, &cands));
            let text = format!("{}{}{}", &doc.src[..start], line, &doc.src[low.range.end..]);
            Back::Edit(Change { text, caret: Caret::Field(up_key, at) })
        }
        Kind::Rule | Kind::Image | Kind::Equation(_) => Back::Move(Caret::Block(upper)),
        Kind::Table(_) | Kind::Code(_) | Kind::Raw => match doc.last_field(upper) {
            Some(k) => Back::Move(Caret::Field(k, doc.rich(k).len())),
            None => Back::Nothing,
        },
    }
}

/// Remove a whole block (an image, divider, table or code block).
pub(crate) fn remove_block(doc: &Doc, block: usize) -> Change {
    let start = doc.blocks[block].range.start;
    let end = doc.end_with_break(block);
    if end > doc.blocks[block].range.end || start == 0 {
        let text = format!("{}{}", &doc.src[..start], &doc.src[end..]);
        return Change { text, caret: Caret::Source(start) };
    }
    // The last line: take the line break before it instead.
    let head = &doc.src[..start];
    let head = head.strip_suffix('\n').map_or(head, |h| h.strip_suffix('\r').unwrap_or(h));
    Change { text: head.to_owned(), caret: Caret::Source(head.len()) }
}

/// The source of the equation that block `block` is.
pub(crate) fn equation_of(doc: &Doc, block: usize) -> Option<&str> {
    match &doc.blocks.get(block)?.kind {
        Kind::Equation(e) => doc.src.get(e.tex.clone()),
        _ => None,
    }
}

/// The note with `tex` as the equation of block `block`, on as many lines as
/// it takes.
pub(crate) fn write_equation(doc: &Doc, block: usize, tex: &str) -> Option<String> {
    let Blk { range, kind: Kind::Equation(_) } = doc.blocks.get(block)? else { return None };
    // A line of marks would end it, and other apps end it at a blank one.
    let marks = |l: &str| dollars::is_marks(l) || super::is_fence_line(l);
    let lines: Vec<&str> = tex.lines().map(str::trim_end).filter(|l| !l.trim().is_empty() && !marks(l)).collect();
    let own = &doc.src[range.clone()];
    let nl = doc.newline;
    let new = match own.split_once('\n') {
        None if lines.len() < 2 => {
            let line = format!("$${}$$", dollars::tidy(lines.first().unwrap_or(&"")));
            dollars::alone(&line).is_some().then_some(line)
        }
        None => None,
        Some((first, rest)) => {
            let first = first.trim_end();
            let last = rest.rsplit('\n').next().filter(|l| marks(l)).unwrap_or(first.trim_end_matches(|c| c != '`' && c != '~'));
            let body: String = lines.iter().flat_map(|l| [l, nl]).collect();
            Some(format!("{first}{nl}{}{last}", if body.is_empty() { nl } else { &body }))
        }
    };
    let new = new.unwrap_or_else(|| format!("$${nl}{}{nl}$$", lines.join(nl)));
    Some(format!("{}{new}{}", &doc.src[..range.start], &doc.src[range.end..]))
}

/// Equation block `block` as a line of text with `tex` in it, or an empty one.
pub(crate) fn equation_in_line(doc: &Doc, block: usize, tex: &str) -> Change {
    let range = doc.blocks[block].range.clone();
    let tex = dollars::tidy(tex);
    let line = if tex.is_empty() { String::new() } else { dollars::write(&tex, false, None, None) };
    let text = format!("{}{line}{}", &doc.src[..range.start], &doc.src[range.end..]);
    let at = usize::from(!line.is_empty());
    Change { text, caret: Caret::Field(FieldKey::body(block), at) }
}

/// The note with an equation of its own lines instead of visible characters
/// `range` of line `key`: below what the line has left.
pub(crate) fn equation_below(doc: &Doc, key: FieldKey, range: Range<usize>, tex: &str) -> Change {
    let left = if range.is_empty() { None } else { Some(Doc::parse(&delete(doc, key, range).text)) };
    let doc = left.as_ref().unwrap_or(doc);
    let Some(b) = doc.blocks.get(key.block) else { return Change { text: doc.src.clone(), caret: Caret::Source(0) } };
    let empty = doc.line(key.block).is_some_and(|p| p.style == LineStyle::default() && p.content.is_empty());
    let mut text = doc.src.clone();
    let at = text[..if empty { b.range.start } else { b.range.end }].chars().count();
    let new = super::commands::insert_block(&mut text, at..at, "$$\n\n$$");
    let start = super::commands::byte_at(&text, new.start);
    let new = Doc::parse(&text);
    let block = new.block_at(start);
    let text = write_equation(&new, block, tex).unwrap_or(text);
    Change { text, caret: Caret::Block(block) }
}

/// Give code block `block` another info string, which names its language.
/// The caret stays where it is.
pub(crate) fn set_code_info(doc: &Doc, block: usize, info: &str) -> Option<String> {
    let Blk { range, kind: Kind::Code(_) } = doc.blocks.get(block)? else { return None };
    let line = &doc.src[range.clone()];
    let line = &line[..line.find(['\r', '\n']).unwrap_or(line.len())];
    let marks = line.len() - line.trim_start().trim_start_matches(['`', '~']).len();
    let rest = &line[marks..];
    // Spaces between the fence and its info string stay.
    let gap = rest.len() - rest.trim_start().len();
    let at = range.start + marks + if gap < rest.len() { gap } else { 0 };
    Some(format!("{}{info}{}", &doc.src[..at], &doc.src[range.start + line.len()..]))
}

/// Put the lines of `blocks` in a code block with this info string: as they
/// are written, without the backslashes that keep text from being markup.
/// Returns the note and how many characters of code there are.
pub(crate) fn wrap_code(doc: &Doc, blocks: std::ops::RangeInclusive<usize>, info: &str) -> Option<(String, usize)> {
    let (first, last) = (doc.blocks.get(*blocks.start())?, doc.blocks.get(*blocks.end())?);
    let lines: Vec<String> = doc
        .blocks
        .get(blocks)?
        .iter()
        .map(|b| {
            let source = &doc.src[b.range.clone()];
            if matches!(b.kind, Kind::Text(_)) { super::unescaped(source) } else { source.to_owned() }
        })
        .collect();
    let code = lines.join(doc.newline);
    let (block, at) = crate::notes::code::block(&code, info, doc.newline);
    let n = block[at].chars().count();
    Some((format!("{}{block}{}", &doc.src[..first.range.start], &doc.src[last.range.end..]), n))
}

/// Turn code block `block` into lines of text that read the same.
pub(crate) fn code_to_text(doc: &Doc, block: usize) -> Option<Change> {
    let Blk { range, kind: Kind::Code(code) } = doc.blocks.get(block)? else { return None };
    let lines: Vec<String> = doc.src[code.body.clone()].split('\n').map(|l| plain_line(l.strip_suffix('\r').unwrap_or(l))).collect();
    let text = format!("{}{}{}", &doc.src[..range.start], lines.join(doc.newline), &doc.src[range.end..]);
    Some(Change { text, caret: Caret::Source(range.start) })
}

/// Insert an empty text line after `block` (or before it), with `text`.
pub(crate) fn insert_line(doc: &Doc, block: usize, below: bool, text: &str) -> Change {
    let nl = doc.newline;
    let b = &doc.blocks[block];
    if below {
        let end = b.range.end;
        let new = format!("{}{nl}{}{}", &doc.src[..end], escape_line_start(&escape_text(text)), &doc.src[end..]);
        Change { text: new, caret: Caret::Field(FieldKey::body(block + 1), text.chars().count()) }
    } else {
        let start = b.range.start;
        let new = format!("{}{}{nl}{}", &doc.src[..start], escape_line_start(&escape_text(text)), &doc.src[start..]);
        Change { text: new, caret: Caret::Field(FieldKey::body(block), text.chars().count()) }
    }
}

/// A whole line of plain text, escaped so it reads back as typed.
fn plain_line(text: &str) -> String {
    escape_line_start(&escape_text(text)).into_owned()
}

/// The matches of `query` (as [`super::matches`] finds them) in the text
/// formatted editing shows, field by field: never in markup, an escape's
/// backslash or a link's address. Each is the source byte range from its
/// first character's Markdown to its last one's, in note order.
pub(crate) fn visible_matches(text: &str, query: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    // Folded as `matches` folds.
    let fold = |c: char| c.to_lowercase().map(|c| if c == 'ς' { 'σ' } else { c });
    let needle: Vec<char> = query.chars().flat_map(fold).collect();
    if needle.is_empty() {
        return out;
    }
    let doc = Doc::parse(text);
    for (block, b) in doc.blocks.iter().enumerate() {
        // A table's cells that are there: one a short row leaves out is empty.
        let cells: Vec<usize> = match &b.kind {
            Kind::Table(t) => t.rows.iter().map(|r| r.cells.len().min(t.cols)).collect(),
            Kind::Rule | Kind::Image => continue,
            _ => vec![1],
        };
        let keys = cells.into_iter().enumerate().flat_map(|(row, n)| (0..n).map(move |col| FieldKey { block, row, col }));
        for key in keys {
            // What a field shows only leaves out characters of its Markdown,
            // so one without the query's letters in order can't hold a match.
            let source = doc.field_range(key).and_then(|r| doc.src.get(r)).unwrap_or("");
            let mut wanted = needle.iter().peekable();
            for c in source.chars().flat_map(fold) {
                if wanted.next_if_eq(&&c).is_some() && wanted.peek().is_none() {
                    break;
                }
            }
            if wanted.peek().is_some() {
                continue;
            }
            let field = Field::new(&doc, key);
            let shown = &field.rich.content.text;
            // Characters before the last match counted, up to that byte.
            let (mut first, mut counted) = (0, 0);
            for m in super::matches(shown, query) {
                first += shown[counted..m.start].chars().count();
                counted = m.start;
                let last = first + shown[m].chars().count() - 1;
                if let (Some(a), Some(z)) = (field.rich.src.get(first), field.rich.src.get(last)) {
                    out.push(field.note_offset(a.start)..field.note_offset(z.end));
                }
            }
        }
    }
    out
}

/// A Markdown shortcut typed at the start of a plain line ("# ", "- ",
/// "1. ", "> ", "[ ] "): the style it asks for and how many visible
/// characters it used.
pub(crate) fn shortcut(text: &str) -> Option<(LineStyle, usize)> {
    let hashes = text.bytes().take_while(|b| *b == b'#').count();
    if (1..=6).contains(&hashes) && text[hashes..].starts_with(' ') {
        return Some((LineStyle { heading: hashes as u8, ..Default::default() }, hashes + 1));
    }
    let list = |list, used| Some((LineStyle { list: Some(list), ..Default::default() }, used));
    for (marker, kind) in [("- [ ] ", List::Task), ("[ ] ", List::Task), ("[] ", List::Task)] {
        if text.starts_with(marker) {
            return list(kind, marker.len());
        }
    }
    for marker in ["- [x] ", "[x] "] {
        if text.starts_with(marker) {
            return Some((LineStyle { list: Some(List::Task), checked: true, ..Default::default() }, marker.len()));
        }
    }
    if text.starts_with("- ") || text.starts_with("* ") || text.starts_with("+ ") {
        return list(List::Bullet, 2);
    }
    if text.starts_with("> ") {
        return list(List::Quote, 2);
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && digits < 10 && (text[digits..].starts_with(". ") || text[digits..].starts_with(") ")) {
        return list(List::Number, digits + 2);
    }
    None
}

/// The style a line of style `own` gets from the shortcut `typed` at its
/// start: a list item takes another marker in its place in the list, and a
/// marker typed again (where Enter had already put one) is just dropped.
/// `None` where it is text: in a quote, and in a heading (`## 1. Methods`)
/// unless it is for another heading.
pub(crate) fn restyled(own: LineStyle, typed: LineStyle) -> Option<LineStyle> {
    match own.list {
        Some(List::Quote) => None,
        Some(_) if typed.heading == 0 => Some(LineStyle { indent: own.indent, heading: own.heading, ..typed }),
        None if own.heading > 0 && typed.heading == 0 => None,
        _ => Some(typed),
    }
}

/// Give a line the style of a shortcut typed at its start, dropping the
/// shortcut's characters.
pub(crate) fn apply_shortcut(doc: &Doc, block: usize, style: LineStyle, used: usize) -> Change {
    let key = FieldKey::body(block);
    let rich = doc.rich(key);
    let b = &doc.blocks[block];
    let rest = rich.content.slice(used..rich.len());
    let src = doc.field_source(key);
    let cut = rich.source_at(used).min(src.len());
    let number = list_number(&rich.content.text).unwrap_or(1);
    // A marker the line has already stays as it's written (with another
    // number if one was typed; `1. ` only asks for a list), and so does what
    // nests an item, which may be a tab.
    let item = doc.line(block).filter(|p| p.style.list.is_some() && style.list.is_some());
    let mut other = false;
    let prefix = item.map(|p| {
        let own = &doc.src[b.range.start..p.content.start];
        let (nest, marker) = own.split_at(p.style.indent.min(own.len()));
        if p.style != style {
            return format!("{nest}{}", line_prefix(LineStyle { indent: 0, ..style }, number));
        }
        other = number != 1 && list_number(marker).is_some_and(|own| own != number);
        if !other {
            return own.to_owned();
        }
        format!("{nest}{number}{}", marker.trim_start_matches(|c: char| c.is_ascii_digit()))
    });
    let line = render_line(style, number, prefix.as_deref(), &rest, rich.empties_in(used..usize::MAX, 0), vec![src[cut..].to_owned()]);
    let mut text = format!("{}{}{}", &doc.src[..b.range.start], line, &doc.src[b.range.end..]);
    if other || style.list == Some(List::Number) && item.is_some_and(|p| p.style.list != style.list) {
        // What is under it moves in, and the list counts again, from the
        // number typed if one was.
        let typed = (number != 1).then(|| doc.line_index(b.range.start));
        super::lists::numbered_from(&doc.src, &mut text, 0..0, typed);
    }
    Change { text, caret: Caret::Field(key, 0) }
}


/// Table edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TableOp {
    /// Insert an empty row before row `n` (rows count the header as 0).
    InsertRow(usize),
    DeleteRow(usize),
    /// Insert an empty column before column `n`.
    InsertCol(usize),
    DeleteCol(usize),
    /// Put columns left, centred or right.
    Align(Range<usize>, Align),
    Delete,
}

pub(crate) fn table_op(doc: &Doc, block: usize, op: TableOp) -> Option<Change> {
    let t = doc.table(block)?;
    let b = &doc.blocks[block];
    let nl = doc.newline;
    let cols = t.cols;
    match op {
        TableOp::InsertRow(r) => {
            let r = r.clamp(1, t.rows.len());
            let row = format!("|{}", "  |".repeat(cols));
            let text = if r < t.rows.len() {
                let at = t.rows[r].line.start;
                format!("{}{row}{nl}{}", &doc.src[..at], &doc.src[at..])
            } else {
                let at = b.range.end;
                format!("{}{nl}{row}{}", &doc.src[..at], &doc.src[at..])
            };
            Some(Change { text, caret: Caret::Field(FieldKey { block, row: r, col: 0 }, 0) })
        }
        TableOp::DeleteRow(r) => {
            if r == 0 || r >= t.rows.len() {
                return None;
            }
            let line = t.rows[r].line.clone();
            // Remove the row with the line break before it.
            let head = &doc.src[..line.start];
            let start = head.strip_suffix('\n').map_or(head, |h| h.strip_suffix('\r').unwrap_or(h)).len();
            let text = format!("{}{}", &doc.src[..start], &doc.src[line.end..]);
            let row = r.min(t.rows.len() - 2);
            Some(Change { text, caret: Caret::Field(FieldKey { block, row, col: 0 }, 0) })
        }
        TableOp::InsertCol(c) | TableOp::DeleteCol(c) => {
            let insert = matches!(op, TableOp::InsertCol(_));
            if !insert && cols <= 1 {
                return table_op(doc, block, TableOp::Delete);
            }
            let mut out = String::with_capacity(doc.src.len() + 64);
            out.push_str(&doc.src[..b.range.start]);
            let lines: Vec<&str> = doc.src[b.range.clone()].split('\n').collect();
            for (i, raw) in lines.iter().enumerate() {
                let (line, cr) = raw.strip_suffix('\r').map_or((*raw, ""), |l| (l, "\r"));
                let new = rebuild_row(line, |cells| {
                    if insert {
                        while cells.len() < c {
                            cells.push("  ".to_owned());
                        }
                        let cell = if i == 1 { " --- " } else { "  " };
                        cells.insert(c.min(cells.len()), cell.to_owned());
                    } else if c < cells.len() {
                        cells.remove(c);
                    }
                });
                if i > 0 {
                    out.push('\n');
                }
                out.push_str(&new);
                out.push_str(cr);
            }
            out.push_str(&doc.src[b.range.end..]);
            let col = if insert { c } else { c.min(cols - 2) };
            Some(Change { text: out, caret: Caret::Field(FieldKey { block, row: 0, col }, 0) })
        }
        TableOp::Align(of, align) => {
            // Only those columns' cells of the divider row change.
            let line = doc.src[b.range.clone()].split_inclusive('\n').next()?.len() + b.range.start;
            let divider = doc.src[line..b.range.end].lines().next()?;
            let mut text = doc.src.clone();
            for (col, raw) in cell_spans(divider).into_iter().enumerate().rev() {
                if !of.contains(&col) || t.aligns.get(col).is_none_or(|&now| now == align) {
                    continue;
                }
                let cell = &divider[raw.clone()];
                let old = cell.trim();
                let at = line + raw.start + (cell.len() - cell.trim_start().len());
                let (left, right) = match align {
                    Align::Min => ("", ""),
                    Align::Center => (":", ":"),
                    Align::Max => ("", ":"),
                };
                // As wide as it was, for tables lined up in the source.
                let dashes = "-".repeat(old.len().saturating_sub(left.len() + right.len()).max(3));
                text.replace_range(at..at + old.len(), &format!("{left}{dashes}{right}"));
            }
            Some(Change { text, caret: Caret::Field(FieldKey { block, row: 0, col: of.start }, 0) })
        }
        TableOp::Delete => Some(remove_block(doc, block)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rich(s: &str) -> Rich {
        parse_inline(s)
    }

    fn text_of(change: &Change) -> &str {
        &change.text
    }

    #[test]
    fn visible_text_hides_markup_and_maps_back_to_source() {
        let r = rich(r"**bold** and [[Week 1|lecture]] \* [x](https://e.test) `a*b`");
        assert_eq!(r.content.text, "bold and lecture * x a*b");
        assert!(r.content.attr[0].has(BOLD));
        let lecture = r.content.text.find("lecture").unwrap();
        assert_eq!(r.content.attr[lecture].link.as_deref(), Some(&Link::Wiki(Some("Week 1".into()))));
        // The escaped star owns its backslash.
        let star = r.content.text.chars().position(|c| c == '*').unwrap();
        let s = r"**bold** and [[Week 1|lecture]] \* [x](https://e.test) `a*b`";
        assert_eq!(&s[r.src[star].clone()], r"\*");
        let x = r.content.text.chars().position(|c| c == 'x').unwrap();
        assert_eq!(r.content.attr[x].link.as_deref(), Some(&Link::Url("https://e.test".into())));
        assert!(r.content.attr.last().unwrap().has(CODE));
    }

    #[test]
    fn markdown_round_trips_styles() {
        for s in [
            "plain text",
            "**bold** then *italic* then ***both***",
            "a ~~gone~~ and ==marked== word",
            "[label](https://e.test/x) and [[Note]] and [[Note|alias]]",
            "`code` and ``a`b``",
            "![diagram](assets/cell.png)",
            r"literal \*stars\* and \_under\_",
            "**bold with [link](https://e.test) inside**",
            "<https://e.test>",
        ] {
            let r = rich(s);
            let md = markdown(&r.content);
            assert!(rich(&md).content.same(&r.content), "{s} → {md}");
        }
    }

    #[test]
    fn adjacent_emphasis_never_merges_into_one_run() {
        let mut c = Content::plain("ab");
        c.attr[0].marks = BOLD | ITALIC;
        c.attr[1].marks = BOLD;
        let md = markdown(&c);
        assert!(rich(&md).content.same(&c), "{md}");
        let mut c = Content::plain("one two");
        c.attr[..3].iter_mut().for_each(|a| a.marks = BOLD);
        c.attr[4..].iter_mut().for_each(|a| a.marks = ITALIC);
        let md = markdown(&c);
        assert!(rich(&md).content.same(&c), "{md}");
    }

    #[test]
    fn typing_keeps_the_users_markdown_and_escapes_markers() {
        let doc = Doc::parse("Some __bold__ text\n");
        let key = FieldKey::body(0);
        // Typing inside the bold word keeps the underscores.
        let c = edit(&doc, key, 7..7, "e", &Attr { marks: BOLD, ..Attr::default() });
        assert_eq!(text_of(&c), "Some __boeld__ text\n");
        // A typed star stays literal: alone it needs no escape...
        let c = edit(&doc, key, 0..0, "*", &Attr::default());
        assert_eq!(text_of(&c), "*Some __bold__ text\n");
        // ...but one that would close it gets one.
        let doc2 = Doc::parse(&c.text);
        let c = edit(&doc2, key, 5..5, "*", &Attr::default());
        assert_eq!(text_of(&c), "*Some\\* __bold__ text\n");
        assert_eq!(Doc::parse(&c.text).rich(key).content.text, "*Some* bold text");
        // A space typed after bold text with bold still on moves the marker.
        for (text, range, want) in [
            ("a=b", 2..3, "a\\===b=="), ("a=b", 0..2, "==a\\===b"), ("a=b", 1..2, "a==\\===b"), ("a = b", 0..5, "==a = b=="),
        ] {
            let c = set_mark(&Doc::parse(text), key, range.clone(), MARK, true);
            assert_eq!(c.text, want);
            let r = Doc::parse(&c.text).rich(key).content;
            assert!(r.text == text && r.attr.iter().enumerate().all(|(i, a)| a.has(MARK) == range.contains(&i)));
        }

        let doc = Doc::parse("**bold**");
        let c = edit(&doc, key, 4..4, " x", &Attr { marks: BOLD, ..Attr::default() });
        assert_eq!(text_of(&c), "**bold x**");
        // A heading's '#' typed as text doesn't make a heading.
        let doc = Doc::parse("");
        let c = edit(&doc, key, 0..0, "# not a heading", &Attr::default());
        assert_eq!(text_of(&c), "\\# not a heading");
    }

    #[test]
    fn a_spelling_fix_keeps_the_styles_inside_and_around_the_word() {
        let fixed = |src: &str, key: FieldKey, range: Range<usize>, word: &str| {
            let c = respell(&Doc::parse(src), key, range.clone(), word);
            let end = range.start + word.chars().count();
            assert!(matches!(c.caret, Caret::Field(k, at) if k == key && at == end), "{src}: the caret goes after the word");
            c.text
        };
        let line = FieldKey::body(0);
        // Each new letter takes the styles of the letter at its place.
        assert_eq!(fixed("A re**ci**eve here", line, 2..9, "receive"), "A re**ce**ive here");
        // Letters added at either end of a link stay in it.
        assert_eq!(fixed("[worl](https://x.org) is", line, 0..4, "world"), "[world](https://x.org) is");
        assert_eq!(fixed("[orld](https://x.org) is", line, 0..4, "world"), "[world](https://x.org) is");
        // Plain, emphasised, shortened and swapped words.
        assert_eq!(fixed("Say helo", line, 4..8, "hello"), "Say hello");
        assert_eq!(fixed("*teh* end", line, 0..3, "the"), "*the* end");
        assert_eq!(fixed("a helllo b", line, 2..8, "hello"), "a hello b");
        // A table cell stays one cell.
        let table = "| Wrod | b |\n| --- | --- |\n| x | y |\n";
        assert_eq!(fixed(table, FieldKey { block: 0, row: 0, col: 0 }, 0..4, "Word"), "| Word | b |\n| --- | --- |\n| x | y |\n");
    }

    #[test]
    fn a_bar_typed_into_a_note_link_keeps_where_it_leads() {
        let doc = Doc::parse("See [[Week 2]] now");
        let key = FieldKey::body(0);
        let attr = doc.rich(key).content.inherit(8);
        let c = edit(&doc, key, 8..8, "|", &attr);
        assert_eq!(text_of(&c), "See [[Week 2|Week| 2]] now");
        let r = Doc::parse(&c.text).rich(key);
        assert_eq!(r.content.text, "See Week| 2 now");
        assert_eq!(r.content.attr[4].link.as_deref(), Some(&Link::Wiki(Some("Week 2".into()))));
    }

    #[test]
    fn replacing_what_the_reader_sees_writes_text_not_markdown() {
        let text = "| Part | Job |\n| --- | --- |\n| Nucleus | DNA |\nThe DNA is *here*\n";
        let hits = super::super::matches(text, "DNA");
        let (out, ends, _) = replace_visible(text, &hits, "DNA | *RNA*");
        assert_eq!(out, "| Part | Job |\n| --- | --- |\n| Nucleus | DNA \\| \\*RNA\\* |\nThe DNA | \\*RNA\\* is *here*\n");
        let doc = Doc::parse(&out);
        assert_eq!(doc.rich(FieldKey { block: 0, row: 1, col: 1 }).content.text, "DNA | *RNA*");
        assert_eq!(doc.rich(FieldKey::body(1)).content.text, "The DNA | *RNA* is here");
        // Each replacement's end, in the new text.
        let first = ends[0].unwrap();
        assert_eq!(&out[..first], "| Part | Job |\n| --- | --- |\n| Nucleus | DNA \\| \\*RNA\\*");
        assert!(out[..ends[1].unwrap()].ends_with("The DNA | \\*RNA\\*"));
    }

    #[test]
    fn find_keeps_matches_after_an_escaped_pipe_in_a_cell() {
        let text = "| a | b |\n| --- | --- |\n| DNA \\| RNA | x |\n";
        let hits = visible_matches(text, "RNA");
        assert_eq!(hits.len(), 1, "the match after the escaped pipe is visible");
        // Only the pipe the reader sees counts, not the borders.
        let bars = visible_matches(text, "|");
        assert_eq!(bars.len(), 1);
        let doc = Doc::parse(text);
        let cell = FieldKey { block: 0, row: 1, col: 0 };
        assert_eq!(doc.locate(hits[0].start), Caret::Field(cell, 6));
    }

    #[test]
    fn deleting_a_styled_word_leaves_no_markup() {
        let doc = Doc::parse("a **bold** b");
        let c = edit(&doc, FieldKey::body(0), 2..6, "", &Attr::default());
        assert_eq!(text_of(&c), "a  b");
        let doc = Doc::parse("see [x](https://e.test) now");
        let c = edit(&doc, FieldKey::body(0), 4..5, "", &Attr::default());
        assert_eq!(text_of(&c), "see  now");
    }

    #[test]
    fn line_parts_hide_markers_and_closing_hashes() {
        let p = parse_line("## Title ##");
        assert_eq!(p.style.heading, 2);
        assert_eq!(&"## Title ##"[p.content], "Title");
        let p = parse_line("  - [x] done");
        assert_eq!(p.style, LineStyle { heading: 0, list: Some(List::Task), checked: true, indent: 2 });
        assert_eq!(&"  - [x] done"[p.content], "done");
        let p = parse_line("  indented plain");
        assert_eq!(p.content, 0..16);
        let doc = Doc::parse("## Title ##");
        let c = edit(&doc, FieldKey::body(0), 5..5, "s", &Attr::default());
        assert_eq!(text_of(&c), "## Titles ##");
    }

    #[test]
    fn document_blocks_follow_reading_view() {
        let text = "# Cells\n\n| Part | Job |\n| --- | --- |\n| Nucleus | DNA \\| RNA |\n\n![cell](assets/cell.png)\n---\n```py\nx = 1\n```\n> ```\n> q\n> ```\nend";
        let doc = Doc::parse(text);
        let kinds: Vec<&str> = doc
            .blocks
            .iter()
            .map(|b| match b.kind {
                Kind::Text(_) => "text",
                Kind::Rule => "rule",
                Kind::Image => "image",
                Kind::Code(_) => "code",
                Kind::Raw => "raw",
                Kind::Table(_) => "table",
                Kind::Equation(_) => "equation",
            })
            .collect();
        assert_eq!(kinds, ["text", "text", "table", "text", "image", "rule", "code", "raw", "text"]);
        let t = doc.table(2).unwrap();
        assert_eq!(t.rows.len(), 2);
        let cell = FieldKey { block: 2, row: 1, col: 1 };
        assert_eq!(doc.field_source(cell), "DNA | RNA");
        assert_eq!(doc.rich(cell).content.text, "DNA | RNA");
        let Kind::Code(code) = &doc.blocks[6].kind else { panic!() };
        assert_eq!(&text[code.body.clone()], "x = 1");
        assert_eq!(code.lang, "py");
    }

    #[test]
    fn cells_match_reading_view_splitting() {
        for line in ["| a | b |", "|| Name |", r"| Head \| text | Even \\| End \||", "| x", "|"] {
            let spans: Vec<&str> = cell_spans(line).into_iter().map(|r| line[r].trim()).collect();
            let reading: Vec<&str> = table_cells(line).map(str::trim).collect();
            assert_eq!(spans, reading, "{line}");
        }
    }

    #[test]
    fn editing_a_cell_escapes_pipes_and_keeps_the_row() {
        let text = "| Part | Job |\n| --- | --- |\n| Nucleus |  |\n";
        let doc = Doc::parse(text);
        let key = FieldKey { block: 0, row: 1, col: 1 };
        let c = edit(&doc, key, 0..0, "DNA | RNA", &Attr::default());
        assert_eq!(text_of(&c), "| Part | Job |\n| --- | --- |\n| Nucleus | DNA \\| RNA |\n");
        let doc = Doc::parse(&c.text);
        assert_eq!(doc.rich(key).content.text, "DNA | RNA");
        // A space typed at the end of a cell stays for the next character.
        let c = edit(&doc, key, 9..9, " ", &Attr::default());
        let doc = Doc::parse(&c.text);
        assert_eq!(doc.rich(key).content.text, "DNA | RNA ");
        let c = edit(&doc, key, 10..10, "x", &Attr::default());
        assert!(c.text.contains("| DNA \\| RNA x |"), "{}", c.text);
    }

    #[test]
    fn typing_into_a_missing_cell_extends_the_row() {
        let doc = Doc::parse("| a | b | c |\n| - | - | - |\n| 1 |\n");
        let doc = Doc::parse(&doc.src.replace("| - | - | - |", "| --- | --- | --- |"));
        let key = FieldKey { block: 0, row: 1, col: 2 };
        let c = edit(&doc, key, 0..0, "z", &Attr::default());
        assert_eq!(c.text, "| a | b | c |\n| --- | --- | --- |\n| 1 |  | z |\n");
    }

    #[test]
    fn table_rows_and_columns() {
        let text = "| a | b |\n| --- | --- |\n| 1 | 2 |";
        let doc = Doc::parse(text);
        let c = table_op(&doc, 0, TableOp::InsertRow(2)).unwrap();
        assert_eq!(c.text, "| a | b |\n| --- | --- |\n| 1 | 2 |\n|  |  |");
        let c = table_op(&doc, 0, TableOp::InsertCol(1)).unwrap();
        assert_eq!(c.text, "| a |  | b |\n| --- | --- | --- |\n| 1 |  | 2 |");
        let c = table_op(&doc, 0, TableOp::DeleteCol(0)).unwrap();
        assert_eq!(c.text, "| b |\n| --- |\n| 2 |");
        let c = table_op(&doc, 0, TableOp::DeleteRow(1)).unwrap();
        assert_eq!(c.text, "| a | b |\n| --- | --- |");
        assert!(table_op(&doc, 0, TableOp::DeleteRow(0)).is_none());
        let doc = Doc::parse(&format!("{text}\nafter"));
        assert_eq!(table_op(&doc, 0, TableOp::Delete).unwrap().text, "after");
    }

    #[test]
    fn aligning_a_column_changes_only_its_divider_cell() {
        let op = |text: &str, of: Range<usize>, align| table_op(&Doc::parse(text), 0, TableOp::Align(of, align)).unwrap().text;
        let text = "|a |b| c |\r\n| ----- |---|:-: |\r\n| 1|2 \\| x| 3 |\r\nend";
        assert_eq!(Doc::parse(text).table(0).unwrap().aligns, [Align::Min, Align::Min, Align::Center]);
        assert_eq!(op(text, 0..1, Align::Center), text.replace("-----", ":---:"));
        assert_eq!(op(text, 0..1, Align::Max), text.replace("-----", "----:"));
        assert_eq!(op(text, 1..2, Align::Max), text.replace("|---|", "|---:|"));
        assert_eq!(op(text, 1..3, Align::Min), text.replace(":-: ", "--- "));
        // Where it already is, nothing changes, also when left is spelled out.
        assert_eq!(op(text, 2..9, Align::Center), text);
        assert_eq!(op("|a|b|\n|:--|--:|", 0..1, Align::Min), "|a|b|\n|:--|--:|");
        // Other changes of columns keep it.
        let doc = Doc::parse("| a | b |\n| :-: | --: |\n| 1 | 2 |");
        assert_eq!(table_op(&doc, 0, TableOp::InsertCol(1)).unwrap().text, "| a |  | b |\n| :-: | --- | --: |\n| 1 |  | 2 |");
        assert_eq!(table_op(&doc, 0, TableOp::DeleteCol(0)).unwrap().text, "| b |\n| --: |\n| 2 |");
    }

    #[test]
    fn enter_splits_and_continues_lists() {
        let doc = Doc::parse("- **milk** and eggs\nnext");
        let c = split(&doc, FieldKey::body(0), 9..9, true);
        assert_eq!(c.text, "- **milk** and \n- eggs\nnext");
        let doc = Doc::parse("1. one\n2. two");
        let c = split(&doc, FieldKey::body(0), 3..3, true);
        assert_eq!(c.text, "1. one\n2. \n3. two");
        let doc = Doc::parse("- [x] done");
        let c = split(&doc, FieldKey::body(0), 4..4, true);
        assert_eq!(c.text, "- [x] done\n- [ ] ");
        // An empty item stops the list.
        let doc = Doc::parse("- a\n- ");
        let c = split(&doc, FieldKey::body(1), 0..0, true);
        assert_eq!(c.text, "- a\n");
        // A heading split at its end continues with plain text.
        let doc = Doc::parse("# Title");
        assert_eq!(split(&doc, FieldKey::body(0), 5..5, true).text, "# Title\n");
        // Splitting bold text writes both halves out again.
        let doc = Doc::parse("**ab**");
        assert_eq!(split(&doc, FieldKey::body(0), 1..1, true).text, "**a**\n**b**");
    }

    #[test]
    fn backspace_removes_markers_then_joins_lines() {
        let doc = Doc::parse("first\n## Second");
        let Back::Edit(c) = backspace_at_start(&doc, 1) else { panic!() };
        assert_eq!(c.text, "first\nSecond");
        let doc = Doc::parse(&c.text);
        let Back::Edit(c) = backspace_at_start(&doc, 1) else { panic!() };
        assert_eq!(c.text, "firstSecond");
        assert_eq!(c.caret, Caret::Field(FieldKey::body(0), 5));
        // An empty line above disappears.
        let doc = Doc::parse("\nitem");
        let Back::Edit(c) = backspace_at_start(&doc, 1) else { panic!() };
        assert_eq!(c.text, "item");
        assert_eq!(c.caret, Caret::Field(FieldKey::body(0), 0));
        let doc = Doc::parse("x\n\n---\ny");
        assert!(matches!(backspace_at_start(&doc, 3), Back::Move(Caret::Block(2))));
    }

    #[test]
    fn shortcuts_turn_plain_lines_into_styles() {
        assert_eq!(shortcut("## x").map(|s| s.0.heading), Some(2));
        assert_eq!(shortcut("- ").map(|s| s.0.list), Some(Some(List::Bullet)));
        assert_eq!(shortcut("[] ").map(|s| s.0.list), Some(Some(List::Task)));
        assert_eq!(shortcut("12. ").map(|s| s.1), Some(4));
        assert!(shortcut("#hashtag").is_none());
        let doc = Doc::parse("\\- rest");
        let c = apply_shortcut(&doc, 0, LineStyle { list: Some(List::Bullet), ..Default::default() }, 2);
        assert_eq!(c.text, "- rest");
    }

    #[test]
    fn locate_and_offset_agree() {
        let text = "# Head\n| a | b |\n| --- | --- |\n| x\\|y | z |\n**b** c";
        let doc = Doc::parse(text);
        let at = text.find("z").unwrap();
        let Caret::Field(key, i) = doc.locate(at) else { panic!() };
        assert_eq!((key.row, key.col, i), (1, 1, 0));
        assert_eq!(doc.offset(key, i), at);
        let y = text.find('y').unwrap();
        let Caret::Field(key, i) = doc.locate(y) else { panic!() };
        assert_eq!((key.col, i), (0, 2));
        assert_eq!(doc.offset(key, i), y);
        let c = text.rfind('c').unwrap();
        let Caret::Field(key, i) = doc.locate(c) else { panic!() };
        assert_eq!(i, 2);
        assert_eq!(doc.offset(key, i), c);
    }

    #[test]
    fn links_can_be_added_and_removed() {
        let doc = Doc::parse("read the notes");
        let key = FieldKey::body(0);
        let c = set_link(&doc, key, 9..14, Some(Link::Wiki(Some("Week 1".into()))), "");
        assert_eq!(c.text, "read the [[Week 1|notes]]");
        let doc = Doc::parse(&c.text);
        let c = set_link(&doc, key, 9..14, None, "");
        assert_eq!(c.text, "read the notes");
        let doc = Doc::parse("go ");
        let c = set_link(&doc, key, 3..3, Some(Link::Url("https://e.test".into())), "site");
        assert_eq!(c.text, "go [site](https://e.test)");
        assert_eq!(link_extent(&Doc::parse(&c.text).rich(key).content, 5), Some(3..7));
    }

    #[test]
    fn marks_toggle_with_the_smallest_change() {
        let doc = Doc::parse("make this bold");
        let key = FieldKey::body(0);
        let c = set_mark(&doc, key, 5..9, BOLD, true);
        assert_eq!(c.text, "make **this** bold");
        let doc = Doc::parse(&c.text);
        let c = set_mark(&doc, key, 5..9, BOLD, false);
        assert_eq!(c.text, "make this bold");
    }

    #[test]
    fn copy_gives_plain_text_unless_styled() {
        let doc = Doc::parse("plain **bold** a ![](b.png)c");
        let copy = |range| copy_text(&doc, FieldKey::body(0), range);
        assert_eq!(copy(0..5), ("plain".into(), false));
        assert_eq!(copy(6..10), ("**bold**".into(), true));
        assert_eq!(copy(11..14), ("a ![](b.png)c".into(), true));
        assert_eq!(copy(13..14), ("c".into(), false));
    }

    #[test]
    fn a_web_address_leaves_what_it_touches_alone() {
        let key = FieldKey::body(0);
        let at = |i: usize| i..i;
        let none = Attr::default();
        let again = |doc: &Doc, change: Change| addresses_again(doc, change).text;
        for touched in ["![pic](a.png)", "![](a.png)", "[link](a.md)", "[[Wiki]]", "`code`", "**bold**", "~~(x)~~", "**→**", "*.*", "$x$", "$$x$$"] {
            for (start, end) in [("See ", " z"), ("**A** b ", " z"), ("- See ", ""), ("| See ", " |\n| --- |")] {
                let text = format!("{start}{touched}{end}");
                let mut typed = text.clone();
                for (i, c) in "https://x_y.co".chars().enumerate() {
                    let doc = Doc::parse(&typed);
                    let attr = typing_attr(&doc.rich(key).content, &at(4 + i));
                    typed = again(&doc, edit(&doc, key, at(4 + i), &c.to_string(), &attr));
                }
                assert_eq!(typed, format!("{start}https\\://x_y.co{touched}{end}"));
                // A space or a line break after it makes it a link.
                let doc = Doc::parse(&typed);
                let spaced = again(&doc, edit(&doc, key, at(18), " ", &none));
                assert_eq!(spaced, format!("{start}https://x_y.co {touched}{end}"));
                // (A picture that shows nothing stays at the end of its line.)
                let stays = touched == "![](a.png)" && end.is_empty();
                if !stays && !end.contains('|') {
                    let new = if start.starts_with('-') { "- " } else { "" };
                    assert_eq!(again(&doc, split(&doc, key, at(18), true)), format!("{start}https://x_y.co\n{new}{touched}{end}"));
                }
                // Without the space it is text again, and with it a link.
                let doc = Doc::parse(&spaced);
                let joined = again(&doc, edit(&doc, key, 18..19, "", &none));
                assert_eq!(joined.replace("\\_", "_"), typed);
                let doc = Doc::parse(&joined);
                assert_eq!(again(&doc, edit(&doc, key, at(18), " ", &none)), spaced);
                let doc = Doc::parse(&text);
                let pasted = again(&doc, edit(&doc, key, at(4), "http://a.b", &none));
                assert_eq!(pasted, format!("{start}http\\://a.b{touched}{end}"));
            }
        }
        // One made text on purpose stays.
        let typed = |text: &str, i: usize, t: &str| {
            let doc = Doc::parse(text);
            again(&doc, edit(&doc, key, i..i, t, &typing_attr(&doc.rich(key).content, &(i..i))))
        };
        assert_eq!(typed("https://x.co **b**", 12, "m"), "https://x.com **b**");
        assert_eq!(typed("https\\://x.co", 12, " "), "https\\://x.co ");
        assert_eq!(typed("https\\://x.co, z", 12, " "), "https\\://x.co , z");
        assert_eq!(typed("https\\://x.co/a", 11, " "), "https\\://x.c o/a");
        assert_eq!(typed("**https\\://x.co** foo", 12, "m"), "**https\\://x.com** foo");
        assert_eq!(typed("https\\://a.b x https\\://x.co[link](a.md)", 13, "y"), "https\\://a.b xy https\\://x.co[link](a.md)");
        assert_eq!(typed("https\\://a.b x https\\://x.co[link](a.md)", 26, " "), "https\\://a.b x https://x.co [link](a.md)");
        // Punctuation behind an address's own style is no part of it.
        let joined = |text: &str, at: usize| {
            let doc = Doc::parse(text);
            again(&doc, edit(&doc, key, at..at + 1, "", &none))
        };
        assert_eq!(joined("**https://a.b**. c https://x.co [link](a.md)", 27), "**https://a.b**. c https\\://x.co[link](a.md)");
        assert_eq!(joined("**https://a.b** → c", 11), "**https\\://a.b**→ c");
        // Backslashes of its own stay.
        for (own, shown) in [("*a", 15), ("\\a", 15), ("\\\\*a", 16)] {
            let apart = format!("https://x.co/{own} [link](a.md)");
            assert_eq!(typed(&joined(&apart, shown), shown, " "), apart);
        }
        // One rewritten or copied without what it touches has none either.
        let doc = Doc::parse("- see https\\://x.co/a_b`c` **z**");
        assert_eq!(again(&doc, set_mark(&doc, key, 0..21, CODE, false)), "- see https://x.co/a_bc **z**");
        let doc = Doc::parse("https\\://x.co/a_b*c[link](a.md) *q*");
        assert_eq!(again(&doc, edit(&doc, key, 15..19, " ", &none)), "https://x.co/a_ [ink](a.md) *q*");
        let doc = Doc::parse("**b** https\\://x.co/a*b\\*c`code`");
        assert_eq!(copy_markdown(&doc, key, 2..20), "https://x.co/a*b*c");
        assert_eq!(copy_markdown(&doc, key, 0..20), "**b** https://x.co/a*b*c");
        let doc = Doc::parse("x **b** https\\://x_y.co![](a.png)https://a_b.c");
        assert_eq!(again(&doc, set_mark(&doc, key, 2..15, BOLD, true)), "x **b https\\://x\\_y**.co![](a.png)https://a_b.c");
        // Nor has one that was a link, and what is cut off it is text.
        let doc = Doc::parse("**b** https://x.co/a_b*c*");
        assert_eq!(again(&doc, edit(&doc, key, 18..18, " ", &none)), "**b** https://x.co/a_b \\*c\\*");
        let doc = Doc::parse("**b**https://x_y.co/*a*![pic](a.png)");
        assert_eq!(again(&doc, split(&doc, key, 16..23, true)), "**b**https://x_y.co/\nc](a.png)");
        let doc = Doc::parse("**https\\://x.co**https://k.l");
        assert_eq!(copy_markdown(&doc, key, 0..23), "**https\\://x.co**https://k.l");
        // The others are links again once they touch nothing, whatever did it.
        assert_eq!(typed("**https\\://x.co**[link](a.md)", 12, " "), "**https://x.co** [link](a.md)");
        assert_eq!(typed("https\\://x.co/a[link](a.md)", 12, " "), "https://x.co /a[link](a.md)");
        let doc = Doc::parse("https\\://x.co/a[link](a.md)\nfoo bar");
        assert_eq!(again(&doc, edit(&doc, key, 14..18, "", &none)), "https://x.co/a\nfoo bar");
        assert_eq!(again(&doc, edit(&doc, key, 12..18, "", &none)), "https://x.co\nfoo bar");
        assert_eq!(again(&doc, set_link(&doc, key, 14..18, None, "")), "https://x.co/alink\nfoo bar");
        assert_eq!(again(&doc, paste(&doc, key, at(14), " *a* ")), "https://x.co/a *a* [link](a.md)\nfoo bar");
        let doc = Doc::parse("see https\\://x.co/a_b**bold** z");
        assert_eq!(again(&doc, edit(&doc, key, 12..25, "", &none)), "see https://z");
        assert_eq!(again(&doc, edit(&doc, key, 12..24, "new.com", &none)), "see https://new.com z");
        let doc = Doc::parse("https\\://x.co/a[link](a.md)\nfoo bar");
        let two = Span::new(Spot::new(key, 14), Spot::new(FieldKey::body(1), 3));
        assert_eq!(again(&doc, delete_span(&doc, &two)), "https://x.co/a bar");
        let lines = addresses_again(&doc, insert::plain(&doc, key, at(14), "\nab", &none, true));
        assert_eq!(lines.text, "https://x.co/a\nab[link](a.md)\nfoo bar");
        let caret = |c: Caret| match c {
            Caret::Source(at) => Doc::parse(&lines.text).locate(at),
            c => c,
        };
        assert_eq!(caret(lines.caret), Caret::Field(FieldKey::body(1), 2));
        // Also one with another address in it.
        assert_eq!(typed("http\\://a.b?u=https\\://c.d[link](a.md)", 24, " "), "http://a.b?u=https://c.d [link](a.md)");
        assert_eq!(typed("https\\://x.co**\u{2192}**", 12, " "), "https://x.co **\u{2192}**");
        // With no host yet it is no link, but will be.
        assert_eq!(typed("https\\://[link](a.md)", 8, " "), "https:// [link](a.md)");
        let doc2 = Doc::parse("https\\://z.co[link](a.md)\nhttps\\://a.co");
        let sorted = Change { text: "https\\://a.co\nhttps\\://z.co[link](a.md)".to_owned(), caret: Caret::Block(0) };
        assert_eq!(again(&doc2, sorted.clone()), sorted.text);
        // Not one escaped by hand on another line that changed too.
        let doc2 = Doc::parse("https\\://x.co\nhttps://x.co/a");
        for text in ["https://x.co/a\nhttps\\://x.co", "- **https\\://x.co**\n- **https://x.co/a**"] {
            assert_eq!(again(&doc2, Change { text: text.to_owned(), caret: Caret::Block(0) }), text);
        }
        // What stands before one may need a backslash instead.
        let quoted = "<https\\://x.co[link](a.md) __b__";
        assert_eq!(typed(quoted, 13, ">"), "\\<https://x.co>[link](a.md) **b**");
        assert_eq!(typed(&format!("https\\://y.co {quoted}"), 26, ">"), "https\\://y.co <https\\://x.co>[link](a.md) __b__");
        assert_eq!(typed(&format!("| {quoted} |\n| --- |"), 13, ">"), "| \\<https://x.co>[link](a.md) **b** |\n| --- |");
        assert_eq!(typed("<https\\://x.co> b", 16, "c"), "<https\\://x.co> bc");
        // Many at once, also in one row, and the caret stays.
        let row = "| https\\://x.co/a[l](b) | <https\\://x.co`c` https\\://z.co`d` |\n";
        let doc2 = Doc::parse(&format!("| a | b |\n| --- | --- |\n{}https\\://y.co`c` e", row.repeat(500)));
        let text = doc2.src.replace("[l]", " [l]").replace('`', " `");
        let caret = Caret::Source(text.len());
        let all = addresses_again(&doc2, Change { text, caret });
        let row = "| https://x.co/a [l](b) | <https://x.co `c ` https://z.co `d ` |\n";
        assert_eq!(all.text, format!("| a | b |\n| --- | --- |\n{}https://y.co `c ` e", row.repeat(500)));
        assert_eq!(all.caret, Caret::Field(FieldKey::body(1), 17));
        // Copied together they stay two.
        assert_eq!(copy_text(&doc, key, 0..18).0, "https\\://x.co/a[link](a.md)");
        // Part of one in another style can't be written.
        let doc = Doc::parse("https://x.co/abc");
        assert_eq!(set_mark(&doc, key, 8..12, BOLD, true).text, doc.src);
    }

    #[test]
    fn links_and_pictures_without_text_stay_when_a_line_is_written_again() {
        let key = FieldKey::body(0);
        let bold = Attr { marks: BOLD, ..Attr::default() };
        for more in ["![](a.png)", "[](a.md)", "[[]]", "[[a|]]"] {
            // Text put in, taken out and restyled around it.
            let doc = Doc::parse(&format!("x {more} __y__ z"));
            assert_eq!(edit(&doc, key, 2..2, "b", &bold).text, format!("x {more}**b y** z"));
            assert_eq!(edit(&doc, key, 0..1, "b", &bold).text, format!("**b {more} y** z"));
            assert_eq!(edit(&doc, key, 5..6, "b", &bold).text, format!("x {more} **y b**"));
            assert_eq!(edit(&doc, key, 1..4, "", &bold).text, "x z");
            assert_eq!(set_mark(&doc, key, 0..6, ITALIC, true).text, format!("*x {more} __y__ z*"));
            // A line cut in its bold.
            let doc = Doc::parse(&format!("**x {more} y z**"));
            let c = split(&doc, key, 4..4, true);
            assert_eq!(c.text, format!("**x {more} y**\n **z**"));
        }
        // Text put in place of one takes it out, even when it looks the same.
        let doc = Doc::parse("x ![](a.png)x y");
        assert_eq!(edit(&doc, key, 0..3, "x", &bold).text, "**x** y");
        assert_eq!(edit(&doc, key, 0..2, "x", &bold).text, "**x**![](a.png)x y");
        // A link doesn't become a picture.
        let doc = Doc::parse(r"wow\![](a.md) *i* z");
        assert_eq!(edit(&doc, key, 0..1, "b", &bold).text, r"**b**ow\![](a.md) *i* z");
        assert_eq!(set_mark(&doc, key, 0..6, BOLD, true).text, r"**wow\![](a.md) *i*** z");
        // One that styles have no room beside stays, and one that would show
        // in a web address.
        let doc = Doc::parse(r"y![](a.png) bhttps://i.j\!");
        assert_eq!(edit(&doc, key, 3..10, "x", &Attr::default()).text, r"y![](a.png) bx/i.j\\!");
        let doc = Doc::parse("**y** https://i.j [](a.md)z");
        assert_eq!(edit(&doc, key, 13..14, "", &Attr::default()).text, r"**y** https\://i.j[](a.md)z");
        // Each stays on one of the two lines, those at the end on theirs.
        let doc = Doc::parse("**a![](a.png)** b");
        assert_eq!(split(&doc, key, 1..1, true).text, "**a**\n![](a.png) b");
        let doc = Doc::parse("- a ![](a.png)\n- b");
        assert_eq!(split(&doc, key, 2..2, true).text, "- a ![](a.png)\n- \n- b");
        let doc = Doc::parse("- **a b**![](a.png) c");
        assert_eq!(split(&doc, key, 1..1, true).text, "- **a**\n- **b**![](a.png) c");
        let doc = Doc::parse("[](b.md)\n[](c.md)b");
        assert!(matches!(join(&doc, 0, 1), Back::Edit(c) if c.text == "[](b.md)[](c.md)b"));
        // A link or code that shows only a space is no blank.
        let doc = Doc::parse("b [ ](u)![](a.png)");
        assert_eq!(delete(&doc, key, 0..1).text, " [ ](u)![](a.png)");
        let doc = Doc::parse("- ![](a.png)");
        assert!(matches!(backspace_at_start(&doc, 0), Back::Edit(c) if c.text == "![](a.png)"));
        // Taking the styles off, or a styled word away, leaves it.
        let doc = Doc::parse("x ![](a.png)**y**[](b.md) z");
        assert_eq!(edit(&doc, key, 2..3, "", &Attr::default()).text, "x ![](a.png)[](b.md) z");
        assert_eq!(set_mark(&doc, key, 2..3, BOLD, false).text, "x ![](a.png)y[](b.md) z");
        let clear = look::Restyle::Clear { headings: true, lists: true, links: true };
        assert_eq!(clear.field(&doc, key, 2..3).text, "x ![](a.png)y[](b.md) z");
        // A space after one shows.
        let doc = Doc::parse("- ![](a.png) y");
        assert_eq!(insert::inline(&doc, key, 2..2, "z").text, "- ![](a.png) yz");
        assert_eq!(edit(&doc, key, 2..2, "z", &Attr::default()).text, "- ![](a.png) yz");
        // Nor when the spaces it would start with go.
        let cell = Doc::parse("| x **y** ![](a.png)z |\n| --- |");
        assert_eq!(edit(&cell, key, 0..1, "", &bold).text, "| **y** ![](a.png)z |\n| --- |");
        let c = insert::inline(&cell, key, 0..3, " *v*");
        assert_eq!((c.text.as_str(), c.caret), ("| *v* ![](a.png)z |\n| --- |", Caret::Field(key, 1)));
        let cell = Doc::parse("| x ![](a.png) y |\n| --- |");
        assert_eq!(edit(&cell, key, 4..4, "b", &bold).text, "| x ![](a.png) y**b** |\n| --- |");
    }

    #[test]
    fn code_blocks_take_their_first_line() {
        let doc = Doc::parse("```\n```");
        let c = edit(&doc, FieldKey::body(0), 0..0, "x", &Attr::default());
        assert_eq!(c.text, "```\nx\n```");
        let doc = Doc::parse("```\na\n```");
        let c = edit(&doc, FieldKey::body(0), 1..1, "\nb", &Attr::default());
        assert_eq!(c.text, "```\na\nb\n```");
    }

    #[test]
    fn crlf_notes_keep_their_line_breaks() {
        let doc = Doc::parse("- a\r\nb\r\n");
        let c = split(&doc, FieldKey::body(0), 1..1, true);
        assert_eq!(c.text, "- a\r\n- \r\nb\r\n");
    }

    #[test]
    fn lines_of_pictures_are_recognised() {
        for line in ["![Cell](assets/cell.png)", r#"![x](<my file.png> "t")"#, "  ![a](a.png) ![b](b.png) "] {
            assert!(pictures_line(line), "{line}");
            assert!(matches!(Doc::parse(line).blocks[0].kind, Kind::Image), "{line}");
        }
        for line in ["see ![x](a.png)", "![x](a.png) and more", "`![x](a.png)`", "![[cell.png]]"] {
            assert!(!pictures_line(line), "{line}");
        }
        // A list item's picture stays in its line.
        assert!(matches!(Doc::parse("- ![x](a.png)").blocks[0].kind, Kind::Text(_)));
    }

    #[test]
    fn a_cell_holding_only_a_nonbreaking_space_opens_and_takes_typing() {
        let text = "| a | b |\n| --- | --- |\n|\u{a0}| x |\n";
        let doc = Doc::parse(text);
        let key = FieldKey { block: 0, row: 1, col: 0 };
        let range = doc.field_range(key).unwrap();
        assert!(text.is_char_boundary(range.start), "{range:?}");
        assert_eq!(doc.rich(key).content.text, "");
        let c = edit(&doc, key, 0..0, "y", &Attr::default());
        assert_eq!(Doc::parse(&c.text).rich(key).content.text, "y");
    }

    #[test]
    fn a_backslash_at_the_end_of_a_cell_leaves_the_border_a_border() {
        let doc = Doc::parse("|a|b|\n|---|---|\n|c|d|\n");
        let key = FieldKey { block: 0, row: 0, col: 0 };
        let c = edit(&doc, key, 1..1, "\\", &Attr::default());
        let after = Doc::parse(&c.text);
        assert_eq!(after.table(0).map(|t| t.cols), Some(2), "{}", c.text);
        assert_eq!(after.rich(key).content.text, "a\\");
        assert_eq!(after.rich(FieldKey { block: 0, row: 0, col: 1 }).content.text, "b");
        // A border after an escaped backslash is no escaped pipe: the end of
        // the cell is after the backslash the reader sees.
        let doc = Doc::parse("|a\\\\|b|\n|---|---|\n");
        assert_eq!(doc.rich(key).content.text, "a\\");
        assert_eq!(doc.locate(4), Caret::Field(key, 2));
    }

    #[test]
    fn pasting_an_escaped_pipe_into_a_cell_keeps_the_table() {
        let key = FieldKey { block: 0, row: 0, col: 0 };
        for pasted in ["a\\|b", "a|b"] {
            let doc = Doc::parse("| x | y |\n| --- | --- |\n| 1 | 2 |\n");
            let c = paste(&doc, key, 0..1, pasted);
            let after = Doc::parse(&c.text);
            assert_eq!(after.table(0).map(|t| t.cols), Some(2), "{pasted:?}: {}", c.text);
            assert_eq!(after.rich(key).content.text, "a|b", "{pasted:?}");
            assert_eq!(after.rich(FieldKey { block: 0, row: 0, col: 1 }).content.text, "y");
            assert_eq!(c.caret, Caret::Field(key, 3), "{pasted:?}");
        }
    }

    #[test]
    fn pasting_next_to_a_lone_backslash_keeps_it_a_backslash() {
        // CodeRabbit's case: `\|b` pasted after a cell's trailing backslash.
        let key = FieldKey { block: 0, row: 0, col: 0 };
        let doc = Doc::parse("| a\\ | y |\n| --- | --- |\n");
        let c = paste(&doc, key, 2..2, "\\|b");
        let after = Doc::parse(&c.text);
        assert_eq!(after.table(0).map(|t| t.rows[0].cells.len()), Some(2), "{}", c.text);
        assert_eq!(after.rich(key).content.text, "a\\|b");
        assert_eq!(after.rich(FieldKey { col: 1, ..key }).content.text, "y");
        assert_eq!(c.caret, Caret::Field(key, 4));
        // In a line: before pasted markup, and a pasted backslash before
        // markup that follows.
        let line = FieldKey::body(0);
        let c = paste(&Doc::parse("a\\"), line, 2..2, "*b*");
        assert_eq!(Doc::parse(&c.text).rich(line).content.text, "a\\b", "{}", c.text);
        let c = paste(&Doc::parse("*b*"), line, 0..0, "a\\");
        let after = Doc::parse(&c.text);
        assert_eq!(after.rich(line).content.text, "a\\b", "{}", c.text);
        assert!(after.rich(line).content.attr[2].has(ITALIC), "{}", c.text);
        // In code a backslash is text: pasting next to one adds none.
        let doc = Doc::parse("see `a\\z` here");
        let c = paste(&doc, line, 6..7, "*");
        assert_eq!(c.text, "see `a\\*` here");
        let c = paste(&doc, line, 5..5, "x\\");
        assert_eq!(c.text, "see `ax\\\\z` here");
        let doc = Doc::parse("| `a\\z` | y |\n| --- | --- |");
        let c = paste(&doc, key, 2..3, "*");
        assert_eq!(c.text, "| `a\\*` | y |\n| --- | --- |");
        // But a pipe after it, or a backslash pasted before a pipe in code,
        // would end the cell however the code is written: what was pasted
        // goes in as typed text, and the table keeps its columns.
        let piped = Doc::parse("| `a\\|z` | y |\n| --- | --- |");
        for (doc, range, pasted, shows) in [(&doc, 2..3, "|b", "a\\|b"), (&piped, 1..1, "\\", "a\\|z")] {
            let c = paste(doc, key, range.clone(), pasted);
            let after = Doc::parse(&c.text);
            assert_eq!(after.table(0).map(|t| (t.cols, t.rows[0].cells.len())), Some((2, 2)), "{}", c.text);
            assert_eq!(after.rich(key).content.text, shows, "{}", c.text);
            assert_eq!(after.rich(FieldKey { col: 1, ..key }).content.text, "y");
            assert_eq!(c.caret, Caret::Field(key, range.start + pasted.chars().count()));
        }
    }

    #[test]
    fn deleting_the_last_cell_of_a_row_without_a_closing_pipe_keeps_the_table() {
        let key = FieldKey { block: 0, row: 0, col: 1 };
        let doc = Doc::parse("| a | b\n| --- | ---\n| 1 | 2");
        let c = edit(&doc, key, 0..1, "", &Attr::default());
        let after = Doc::parse(&c.text);
        assert_eq!(after.table(0).map(|t| t.rows[0].cells.len()), Some(2), "{}", c.text);
        assert_eq!(after.rich(key).content.text, "");
        assert_eq!(after.rich(FieldKey { row: 1, ..key }).content.text, "2");
    }

    #[test]
    fn a_new_column_after_a_backslash_ending_a_row_is_its_own() {
        // The row's last cell ends in a backslash and the row has no closing
        // pipe: a column after it, or the cell alone, gets a separator.
        let text = "| a | b\n| --- | ---\n| x | y\\";
        let y = FieldKey { block: 0, row: 1, col: 1 };
        for (op, want_col) in [(TableOp::InsertCol(2), 1), (TableOp::DeleteCol(0), 0)] {
            let c = table_op(&Doc::parse(text), 0, op.clone()).unwrap();
            let after = Doc::parse(&c.text);
            let key = FieldKey { col: want_col, ..y };
            assert_eq!(after.rich(key).content.text, "y\\", "{op:?}: {}", c.text);
            assert_eq!(after.table(0).map(|t| t.rows[1].cells.len()), after.table(0).map(|t| t.cols), "{op:?}: {}", c.text);
        }
        // Even backslashes and escaped pipes are left as they are.
        let c = table_op(&Doc::parse("| a | b |\n| --- | --- |\n| x\\\\ | y\\| |"), 0, TableOp::InsertCol(2)).unwrap();
        assert_eq!(c.text, "| a | b |  |\n| --- | --- | --- |\n| x\\\\ | y\\| |  |");
    }

    #[test]
    fn a_space_typed_at_the_end_of_a_row_without_a_closing_pipe_stays() {
        let key = FieldKey { block: 0, row: 1, col: 1 };
        let doc = Doc::parse("| a | b\n| --- | ---\n| 1 | b");
        let c = edit(&doc, key, 1..1, " ", &Attr::default());
        assert_eq!(c.text, "| a | b\n| --- | ---\n| 1 | b  |");
        let doc = Doc::parse(&c.text);
        assert_eq!((doc.rich(key).content.text.as_str(), c.caret), ("b ", Caret::Field(key, 2)));
        let c = edit(&doc, key, 2..2, "c", &Attr::default());
        assert_eq!(c.text, "| a | b\n| --- | ---\n| 1 | b c |");
        // A row with its closing pipe keeps its form.
        let doc = Doc::parse("| a | b |\n| --- | --- |\n| 1 | b |");
        let c = edit(&doc, key, 1..1, " ", &Attr::default());
        assert_eq!(c.text, "| a | b |\n| --- | --- |\n| 1 | b  |");
    }

    #[test]
    fn code_typed_under_a_fence_that_ends_the_note_goes_on_its_own_line() {
        for (text, want) in [("```", "```\nx\n"), ("```\n", "```\nx\n"), ("```py\n```", "```py\nx\n```")] {
            let doc = Doc::parse(text);
            let c = edit(&doc, FieldKey::body(0), 0..0, "x", &Attr::default());
            assert_eq!(c.text, want, "{text:?}");
        }
    }

    #[test]
    fn list_numbers_too_large_to_count_on_are_kept_not_wrapped() {
        let max = usize::MAX;
        let doc = Doc::parse(&format!("{max}. a"));
        let c = split(&doc, FieldKey::body(0), 1..1, true);
        assert_eq!(c.text, format!("{max}. a\n{max}. "));
        assert_eq!(renumber(&format!("{}. a\n1. b\n", max - 1), 0), format!("{}. a\n{max}. b\n", max - 1));
        assert_eq!(renumber(&format!("{max}. a\n1. b\n"), 0), format!("{max}. a\n{max}. b\n"));
    }

    #[test]
    fn replacing_works_from_what_the_reader_sees_even_when_lines_are_rewritten() {
        // Deleting a bold word takes its markup along; the next match is
        // found after where it was.
        let text = "a**a** a";
        let hits = visible_matches(text, "a");
        assert_eq!(hits.len(), 3);
        let (out, ends, _) = replace_visible(text, &hits[1..2], "");
        assert_eq!(Doc::parse(&out).rich(FieldKey::body(0)).content.text, "a a");
        let end = ends[0].expect("the replacement's end");
        assert!(end <= out.len() && out[end..].contains('a'), "{out:?} {end}");
        // A later replacement may write its line out again in other
        // Markdown; earlier matches are still replaced.
        let text = "\\!a __a__";
        let hits = visible_matches(text, "a");
        let (out, ends, _) = replace_visible(text, &hits, " a");
        let line = Doc::parse(&out).rich(FieldKey::body(0)).content;
        assert_eq!(line.text, "! a  a", "{out:?}");
        assert!(line.attr.last().is_some_and(|a| a.has(BOLD)));
        assert!(ends.iter().all(Option::is_some));
    }

    #[test]
    fn replacing_reports_edits_on_the_text_as_it_was() {
        use crate::notes::images::links::apply;
        let cases = [
            ("a**a** a", "a", "bb"),
            ("\\!a __a__", "a", " a"),
            ("x a ![i](i.png)\ny a\n\n| a | a |\n| - | - |\n| a | é |\n", "a", "|"),
            ("**ab** ab *ab*\nab", "ab", ""),
            ("é a é", "é", "e*"),
        ];
        for (text, query, with) in cases {
            let hits = visible_matches(text, query);
            assert!(!hits.is_empty(), "{text:?}");
            let (out, _, edits) = replace_visible(text, &hits, with);
            assert_ne!(out, text);
            assert_eq!(apply(text, &edits), out, "{text:?} {edits:?}");
            assert!(edits.windows(2).all(|w| w[0].range.end <= w[1].range.start), "{edits:?}");
        }
        // Edits that overlap are merged into one on the earlier text.
        let mut edits = Vec::new();
        compose_edit(&mut edits, "abcdef", "abcXef", 3..4);
        compose_edit(&mut edits, "abcXef", "aYcXef", 1..2);
        assert_eq!(edits.len(), 2, "{edits:?}");
        compose_edit(&mut edits, "aYcXef", "aZZZef", 1..4);
        assert_eq!(apply("abcdef", &edits), "aZZZef");
        assert_eq!(edits.len(), 1, "{edits:?}");
        compose_edit(&mut edits, "aZZZef", "aZZZef", 2..2);
        assert_eq!(edits.len(), 1);
        // Edits that only touch stay apart.
        let mut edits = Vec::new();
        compose_edit(&mut edits, "abcd", "abXd", 2..3);
        compose_edit(&mut edits, "abXd", "aYXd", 1..2);
        let edit = |range: Range<usize>, text: &str| Edit { range, text: text.into() };
        assert_eq!(edits, vec![edit(1..2, "Y"), edit(2..3, "X")]);
    }

    #[test]
    fn replacing_part_by_part_gives_what_replacing_one_by_one_does() {
        let cases = [
            ("a**a** a\n- a *a*\n1. a\n> a", "a", "bb"),
            ("| a | a |\n| --- | --- |\n| a | é a |\n| x |\n\nafter a", "a", "x|y"),
            ("| a | b\r\n| --- | ---\r\n| a a | a\r\n", "a", "*"),
            ("```\na code a\n```\na", "a", "z"),
            ("see [a](http://a.org) and [[a|a]] a", "a", "q"),
        ];
        for (text, query, with) in cases {
            let doc = Doc::parse(text);
            let hits = visible_matches(text, query);
            let spots: Vec<_> = hits
                .iter()
                .map(|h| match (doc.locate(h.start), doc.locate(h.end)) {
                    (Caret::Field(key, a), Caret::Field(kb, b)) if key == kb && a < b => Some((key, a..b)),
                    _ => None,
                })
                .collect();
            let fast = replace_by_part(&doc, &spots, with).expect("each part reads the same on its own");
            let slow = replace_one_by_one(Doc::parse(text), &spots, with);
            assert_eq!(fast, slow, "{text:?}");
            assert_eq!(apply(text, &fast.2), fast.0);
        }
        // A drop waiting between two matches of one line keeps its place:
        // each match is an edit of its own.
        use crate::notes::images::marks::{Gravity, Marks};
        let text = "todo middle todo";
        let mut marks = Marks::default();
        let drop = marks.add(text, text.find("dle").unwrap(), Gravity::Before, 1);
        let (out, _, edits) = replace_visible(text, &visible_matches(text, "todo"), "done");
        assert_eq!(edits.len(), 2);
        marks.follow_edits(&edits, &out);
        assert_eq!(marks.get(drop), Some((out.find("dle").unwrap(), false)));
        // Thousands of matches are replaced without parsing the note again
        // for each one.
        let big: String = (0..20_000).map(|i| format!("- todo item {i}\n")).collect();
        let hits = visible_matches(&big, "todo");
        let started = std::time::Instant::now();
        let (out, ends, edits) = replace_visible(&big, &hits, "done");
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(!out.contains("todo") && out.matches("done").count() == 20_000);
        assert_eq!((ends.iter().flatten().count(), edits.len()), (20_000, 20_000));
        // So are thousands in one long line: words, escaped Markdown, and
        // whole bold words deleted (each took seconds to minutes when every
        // match read the line again).
        for (word, query, with, count) in [("todo", "todo", "done", 4000), ("a\\_b", "a_b", "c", 2000), ("**todo**", "todo", "", 2000)] {
            let line: String = (0..count).map(|i| format!("{word} w{i} ")).collect();
            let hits = visible_matches(&line, query);
            let started = std::time::Instant::now();
            let (out, ends, edits) = replace_visible(&line, &hits, with);
            assert!(started.elapsed() < std::time::Duration::from_secs(5), "{word:?}: {:?}", started.elapsed());
            assert_eq!(Doc::parse(&out).rich(FieldKey::body(0)).content.text, (0..count).map(|i| format!("{with} w{i} ")).collect::<String>());
            assert_eq!((ends.iter().flatten().count(), edits.len()), (count, count));
        }
    }

    #[test]
    fn a_drop_waiting_at_a_match_goes_after_its_replacement() {
        use crate::notes::images::marks::{Gravity, Marks};
        // (note, match, replacement, where the drop waits, where it goes)
        let cases = [
            ("todo X", "todo", "todos", 4, 5),
            ("aaaa X", "aa", "aaa", 2, 3),
            ("aaaa X", "aa", "aaa", 4, 6),
            ("**todo** X", "todo", "todos", 6, 7),
            ("x todo", "todo", "done", 2, 2),
        ];
        for (text, query, with, at, want) in cases {
            let mut marks = Marks::default();
            let drop = marks.add(text, at, Gravity::Before, 1);
            let hits = visible_matches(text, query);
            let doc = Doc::parse(text);
            let spots: Vec<_> = hits
                .iter()
                .map(|h| match (doc.locate(h.start), doc.locate(h.end)) {
                    (Caret::Field(key, a), Caret::Field(kb, b)) if key == kb && a < b => Some((key, a..b)),
                    _ => None,
                })
                .collect();
            let slow = replace_one_by_one(Doc::parse(text), &spots, with);
            let (out, _, edits) = replace_visible(text, &hits, with);
            assert_eq!((&out, &edits), (&slow.0, &slow.2), "{text:?}");
            marks.follow_edits(&edits, &out);
            assert_eq!(marks.get(drop).map(|(at, _)| at), Some(want), "{text:?} → {out:?}: {edits:?}");
        }
    }

    #[test]
    fn each_replacement_ends_where_it_ends_in_the_new_note() {
        for (text, query, with, want) in [
            ("x x", "x", "yy", vec![2, 5]),
            ("aaa bbb aaa", "aaa", "c", vec![1, 7]),
            ("| xx | xx |\n| --- | --- |", "xx", "y", vec![3, 7]),
            ("*x* x", "x", "yyy", vec![4, 9]),
        ] {
            let hits = visible_matches(text, query);
            let (out, ends, _) = replace_visible(text, &hits, with);
            assert_eq!(ends, want.iter().map(|&e| Some(e)).collect::<Vec<_>>(), "{text:?} → {out:?}");
            let doc = Doc::parse(text);
            let spots: Vec<_> = hits
                .iter()
                .map(|h| match (doc.locate(h.start), doc.locate(h.end)) {
                    (Caret::Field(key, a), Caret::Field(kb, b)) if key == kb && a < b => Some((key, a..b)),
                    _ => None,
                })
                .collect();
            assert_eq!(replace_one_by_one(doc, &spots, with).1, ends, "{text:?}");
        }
    }

    #[test]
    fn replacing_a_part_at_once_reads_as_replacing_one_by_one() {
        let notes = [
            "a todo b todo c", "**todo** x **todo**", "to**do** todo", "a\\_b a_b", "*todo* and _todo_", "`todo` todo",
            "[todo](http://x.org) todo", "[[todo]] [[a|todo]]", "<https://todo.org> https://todo.org", "# todo #",
            "- [ ] todo\n1. todo", "> todo todo", "| todo | b |\n| --- | --- |\n| todo todo | todo |",
            "| todo | b\n| --- | ---\n| x | todo", "```\ntodo\n```", "todo &amp; todo", "x*todo*y todo", "~~todo~~ todo",
            "==todo== todo", "todo\\", "**todo todo**", "a **todo** b", "***todo***", "todo_todo", "x todo*y",
            "| a\\|todo | b |\n| --- | --- |\n| x\\|todo | todo |", "todo  \ntodo",
            // A line that would read as a table's header over the next.
            "todo a | b |\n| --- | --- |",
        ];
        let withs = [
            "", "x", "*", "**", "_", "|", "\\", "`", "[", "]", "# ", "1. ", "a*b", "*a*", "<http", "~", "==", " ", "x ", " x",
            "&amp;", "todo todo", "[[n]]", "|x|", "```",
        ];
        let mut at_once = 0;
        for text in notes {
            for query in ["todo", "do", "o", "&", "a_b"] {
                let hits = visible_matches(text, query);
                for with in withs.iter().filter(|_| !hits.is_empty()) {
                    let doc = Doc::parse(text);
                    let spots = place_matches(&doc, &hits);
                    let slow = replace_one_by_one(Doc::parse(text), &spots, with);
                    let Some(fast) = replace_by_part(&doc, &spots, with) else { continue };
                    at_once += 1;
                    let case = format!("{text:?} {query:?} -> {with:?}: {:?} vs {:?}", fast.0, slow.0);
                    // The same blocks, each field showing the same.
                    let (a, b) = (Doc::parse(&fast.0), Doc::parse(&slow.0));
                    assert_eq!(a.blocks.len(), b.blocks.len(), "{case}");
                    for (block, (x, y)) in a.blocks.iter().zip(&b.blocks).enumerate() {
                        assert_eq!(std::mem::discriminant(&x.kind), std::mem::discriminant(&y.kind), "{case}");
                        for (row, col) in (0..4).flat_map(|row| (0..3).map(move |col| (row, col))) {
                            let key = FieldKey { block, row, col };
                            assert_eq!(a.field_kind(key), b.field_kind(key), "{case}");
                            assert!(a.rich(key).content.same(&b.rich(key).content), "{case}");
                        }
                    }
                    // Its edits make it, and each replacement ends where it says.
                    assert_eq!(apply(text, &fast.2), fast.0, "{case}");
                    assert_eq!(fast.1.iter().map(Option::is_some).collect::<Vec<_>>(), slow.1.iter().map(Option::is_some).collect::<Vec<_>>(), "{case}");
                    let n = with.chars().count();
                    for (spot, end) in spots.iter().zip(&fast.1) {
                        let (Some((key, r)), Some(end)) = (spot, end) else { continue };
                        // The matches before it in its field.
                        let before: Vec<&Range<usize>> = spots.iter().flatten().filter(|(k, q)| k == key && q.start < r.start).map(|(_, q)| q).collect();
                        let mut wanted: Vec<char> = doc.rich(*key).content.text.chars().collect();
                        for (_, q) in spots.iter().flatten().rev().filter(|(k, _)| k == key) {
                            wanted.splice(q.clone(), with.chars());
                        }
                        if a.rich(*key).content.text != wanted.iter().collect::<String>() {
                            // What Markdown can't hold (a space starting a
                            // line) is written as typing writes it.
                            assert_eq!(fast.0, slow.0, "{case}");
                            continue;
                        }
                        let at = r.start + n + before.len() * n - before.iter().map(|q| q.len()).sum::<usize>();
                        assert_eq!(a.locate(*end), Caret::Field(*key, at), "{case} at {end}");
                    }
                }
            }
        }
        assert!(at_once > 1000, "{at_once}");
    }

    #[test]
    fn backticks_typed_in_code_never_end_its_block() {
        let key = FieldKey::body(0);
        for (text, typed, fences) in [
            ("```\nlet a;\n```", "```", "````"),
            ("```rust\nlet a;\n```\nafter", "````", "`````"),
            ("~~~\nlet a;\n~~~", "~~~~ ", "~~~~~"),
            ("```\nlet a;", "```", "````"),
            ("```\n```", "```", "````"),
        ] {
            let doc = Doc::parse(text);
            let len = doc.rich(key).len();
            let out = edit(&doc, key, 0..len, typed, &Attr::default()).text;
            let new = Doc::parse(&out);
            assert_eq!(new.blocks.len(), doc.blocks.len(), "{out:?}");
            assert_eq!(new.rich(key).content.text, typed, "{out:?}");
            assert!(out.starts_with(fences) && (text.matches(['`', '~']).count() == 3 || out.trim_end_matches("\nafter").ends_with(fences)), "{out:?}");
        }
        // In a nested list item, with tabs.
        let doc = Doc::parse("- a\n\t- b\n\t\t```\n\t\tx\n\t\t```");
        let key = FieldKey::body(2);
        let out = edit(&doc, key, 0..doc.rich(key).len(), "\t\t```", &Attr::default()).text;
        assert_eq!(out, "- a\n\t- b\n\t\t````\n\t\t```\n\t\t````");
        let key = FieldKey::body(0);
        // Code that doesn't close the block keeps its fences.
        let doc = Doc::parse("```\nlet a;\n```");
        assert_eq!(edit(&doc, key, 0..0, "``` x ", &Attr::default()).text, "```\n``` x let a;\n```");
    }

    #[test]
    fn what_markdown_cant_hold_is_written_as_text_not_as_a_new_block() {
        // Inline code can't start with a backtick here: the text stays
        // what was typed, in a line that stays a line (not a code fence).
        let key = FieldKey::body(0);
        let doc = Doc::parse("`todo` b");
        let attr = typing_attr(&doc.rich(key).content, &(0..4));
        let out = edit(&doc, key, 0..4, "```", &attr).text;
        let new = Doc::parse(&out);
        assert!(matches!(new.blocks[..], [Blk { kind: Kind::Text(_), .. }]), "{out:?}");
        assert_eq!(new.rich(key).content.text, "``` b", "{out:?}");
        // In a cell, it stays one cell.
        let doc = Doc::parse("| `a` | b |\n| --- | --- |");
        let attr = typing_attr(&doc.rich(key).content, &(0..1));
        let out = edit(&doc, key, 0..1, "`", &attr).text;
        let new = Doc::parse(&out);
        assert!(matches!(&new.blocks[0].kind, Kind::Table(t) if t.cols == 2), "{out:?}");
        assert_eq!(new.rich(key).content.text, "`", "{out:?}");
        // The rest of the line keeps its pictures and links: only the typed
        // text goes in plain.
        let text = "`todo` see ![diagram](cell.png) and [x](http://a.org)";
        let doc = Doc::parse(text);
        let attr = typing_attr(&doc.rich(key).content, &(0..4));
        let out = edit(&doc, key, 0..4, "```", &attr).text;
        let c = Doc::parse(&out).rich(key).content;
        assert_eq!(c.text, "``` see diagram and x", "{out:?}");
        assert!(matches!(c.attr[8].link.as_deref(), Some(Link::Image(d)) if d == "cell.png"), "{out:?}");
        assert!(matches!(c.attr[20].link.as_deref(), Some(Link::Url(d)) if d == "http://a.org"), "{out:?}");
        // A backtick typed at the end of inline code goes in after it, and
        // the rest of the line keeps its styles.
        let doc = Doc::parse("`todo` *b* c");
        let attr = typing_attr(&doc.rich(key).content, &(1..4));
        let out = edit(&doc, key, 1..4, "`", &attr).text;
        assert_eq!(out, "`t`\\` *b* c");
        // So does a deletion that leaves code or a web address that can't be
        // written: that code or address goes plain, the picture stays.
        for (text, cut, shows) in [
            ("see ``a`b`` and ![diagram](cell.png)", 4..5, "see `b and diagram"),
            ("see ``a`b`` and ![diagram](cell.png)", 6..7, "see a` and diagram"),
            // Right next to the picture, only the code the deletion changed
            // goes plain, on either side.
            ("see ``a`b``![diagram](cell.png)", 6..7, "see a`diagram"),
            ("![diagram](cell.png)``b`a`` see", 7..8, "diagram`a see"),
            ("<https://a.org> and ![diagram](cell.png)", 0..8, "a.org and diagram"),
        ] {
            let out = edit(&Doc::parse(text), key, cut, "", &Attr::default()).text;
            let c = Doc::parse(&out).rich(key).content;
            assert_eq!(c.text, shows, "{out:?}");
            let picture = c.text.find("diagram").unwrap();
            assert!(matches!(c.attr[picture].link.as_deref(), Some(Link::Image(d)) if d == "cell.png"), "{out:?}");
        }
        // A style that can't be written leaves the line as it was.
        let text = "\\` see ![diagram](cell.png)";
        let doc = Doc::parse(text);
        assert_eq!(doc.rich(key).content.text, "` see diagram");
        assert_eq!(set_mark(&doc, key, 0..1, CODE, true).text, text);
    }

    #[test]
    fn a_replacement_that_changes_nothing_moves_no_drop() {
        use crate::notes::images::marks::{Gravity, Marks};
        let text = "todo X";
        let hits = visible_matches(text, "todo");
        let doc = Doc::parse(text);
        let one_by_one = replace_one_by_one(Doc::parse(text), &place_matches(&doc, &hits), "todo");
        for (out, ends, edits) in [replace_visible(text, &hits, "todo"), one_by_one] {
            assert_eq!((out.as_str(), ends), (text, vec![Some(4)]));
            let mut marks = Marks::default();
            let drop = marks.add(text, 2, Gravity::Before, 1);
            marks.follow_edits(&edits, &out);
            assert_eq!(marks.get(drop), Some((2, false)), "{edits:?}");
        }
        // A change of case is a change.
        assert_eq!(replace_visible("Todo X", &visible_matches("Todo X", "todo"), "todo").2.len(), 1);
    }

    #[test]
    fn a_drop_in_a_code_block_stays_out_of_its_grown_fences() {
        use crate::notes::images::marks::{Gravity, Marks};
        // Backticks put in for each `a` make the fences longer; the drop at
        // the second `a` stays at the start of that line.
        let text = "```\na\na\n```";
        let mut marks = Marks::default();
        let drop = marks.add(text, 6, Gravity::Before, 1);
        let (out, _, edits) = replace_visible(text, &visible_matches(text, "a"), "```");
        assert_eq!(out, "````\n```\n```\n````");
        assert_eq!(apply(text, &edits), out);
        assert_eq!(edits.len(), 4, "{edits:?}");
        marks.follow_edits(&edits, &out);
        assert_eq!(marks.get(drop).map(|(at, _)| at), Some(9));
    }

    #[test]
    fn a_field_read_once_places_carets_as_the_note_does() {
        let text = "| a\\|b\\|c | \\| |\n| --- | --- |\n| x **y** \\|z | w |\n\n# Head *x* #\n---\n- [ ] item";
        let doc = Doc::parse(text);
        // Each byte's field, as finding it row by row and cell by cell.
        for at in 0..=text.len() {
            let block = doc.block_at(at);
            let want = match &doc.blocks[block].kind {
                Kind::Rule | Kind::Image => Err(block),
                Kind::Table(t) => {
                    let row = t.rows.iter().rposition(|r| r.line.start <= at).unwrap_or(0);
                    let col = t.rows[row].cells.iter().rposition(|c| c.start <= at).unwrap_or(0).min(t.cols - 1);
                    Ok(FieldKey { block, row, col })
                }
                _ => Ok(FieldKey::body(block)),
            };
            assert_eq!(doc.field_at(at), want, "at {at}");
        }
        for (block, b) in doc.blocks.iter().enumerate() {
            let keys: Vec<FieldKey> = match &b.kind {
                Kind::Table(t) => (0..t.rows.len()).flat_map(|row| (0..t.cols).map(move |col| FieldKey { block, row, col })).collect(),
                Kind::Rule | Kind::Image => continue,
                _ => vec![FieldKey::body(block)],
            };
            for key in keys {
                let field = Field::new(&doc, key);
                let rich = doc.rich(key);
                let range = doc.field_range(key).unwrap();
                for at in range.start.saturating_sub(2)..(range.end + 2).min(text.len()) {
                    assert_eq!(field.visible(at), rich.visible_at(doc.field_offset(key, at)), "{key:?} at {at}");
                }
                for rel in 0..=doc.field_source(key).len() {
                    assert_eq!(field.note_offset(rel), doc.source_offset(key, rel), "{key:?} rel {rel}");
                }
            }
        }
    }

    #[test]
    fn find_in_formatted_text_matches_only_what_the_reader_sees() {
        // An escape's backslash isn't shown; the character it escapes is.
        assert!(visible_matches("a \\* b", "\\").is_empty());
        assert_eq!(visible_matches("a \\* b", "*"), vec![2..4]);
        // Words split by markup read as one.
        assert_eq!(visible_matches("**a**b", "ab"), vec![2..6]);
        // Markers, link addresses and headings' hashes aren't text.
        assert!(visible_matches("# Title\n- [x] done [here](http://x.org)", "x").is_empty());
        assert_eq!(visible_matches("# Title\n- [x] done", "title"), vec![2..7]);
    }

    #[test]
    fn links_side_by_side_stay_two_links() {
        let doc = Doc::parse("[[Alpha]][[Beta]]");
        let key = FieldKey::body(0);
        let c = doc.rich(key).content;
        assert_eq!(c.text, "AlphaBeta");
        assert_eq!(link_extent(&c, 0), Some(0..5));
        assert_eq!(link_extent(&c, 6), Some(5..9));
        assert_eq!(markdown(&c), "[[Alpha]][[Beta]]");
        // Typing in one, or deleting what stood between them, keeps both.
        assert_eq!(edit(&doc, key, 2..2, "x", &typing_attr(&c, &(2..2))).text, "[[Alxpha]][[Beta]]");
        let doc = Doc::parse("[[A]] [[B]]");
        assert_eq!(edit(&doc, key, 1..2, "", &Attr::default()).text, "[[A]][[B]]");
        // A link made right after another is a link of its own.
        let doc = Doc::parse("[[A]]B");
        assert_eq!(set_link(&doc, key, 1..2, Some(Link::Wiki(None)), "").text, "[[A]][[B]]");
        let doc = Doc::parse("<https://a.org><https://b.org>");
        let c = doc.rich(key).content;
        assert_eq!(link_extent(&c, 0), Some(0..13));
        assert_eq!(markdown(&c), "<https://a.org><https://b.org>");
    }

    #[test]
    fn a_code_blocks_language_changes_in_its_own_line_only() {
        let set = |text: &str, info: &str| set_code_info(&Doc::parse(text), 1, info).unwrap();
        assert_eq!(set("a\n```\nb\n```\nc", "rust"), "a\n```rust\nb\n```\nc");
        assert_eq!(set("a\n```py\nb\n```\nc", ""), "a\n```\nb\n```\nc");
        assert_eq!(set("a\r\n  ~~~  py  \r\nb\r\n  ~~~\r\nc", "go"), "a\r\n  ~~~  go\r\nb\r\n  ~~~\r\nc");
        assert_eq!(set("a\n```", "go"), "a\n```go");
        assert_eq!(set_code_info(&Doc::parse("a\nb"), 1, "go"), None);
        assert_eq!(set_code_info(&Doc::parse("a\nb"), 7, "go"), None);
    }

    #[test]
    fn a_change_of_case_goes_around_equations() {
        let key = FieldKey::body(0);
        for (from, to) in [("Stra\u{df}e $x$", "STRASSE $x$"), ("a\u{df} $x$ b\u{df} $y$c", "ASS $x$ BSS $y$C"), ("ab $x$", "AB $x$")] {
            let doc = Doc::parse(from);
            let text = doc.rich(key).content.text;
            let c = set_text(&doc, key, 0..text.chars().count(), &text.to_uppercase());
            assert_eq!(c.text, to);
        }
    }

    #[test]
    fn plain_text_with_dollar_signs_stays_plain() {
        let want = Content { text: "a $x$".into(), attr: vec![Attr::default(); 5] };
        let line = new_line(LineStyle::default(), 1, &want).expect("a line");
        assert_eq!(Doc::parse(&line).rich(FieldKey::body(0)).content.text, "a $x$", "{line}");
    }

    #[test]
    fn lines_go_into_a_code_block_and_out_again() {
        for nl in ["\n", "\r\n"] {
            // An escaped character is the character itself in code.
            let text = ["# T", "let a = \\*b;", "", "- c", "end"].join(nl);
            let (wrapped, n) = wrap_code(&Doc::parse(&text), 1..=3, "rust").unwrap();
            let code = ["let a = *b;", "", "- c"].join(nl);
            assert_eq!(wrapped, ["# T", "```rust", &code, "```", "end"].join(nl));
            assert_eq!(n, code.chars().count());
            // Back out, it reads the same: what would be markup is escaped.
            let doc = Doc::parse(&wrapped);
            let c = code_to_text(&doc, 1).unwrap();
            let doc = Doc::parse(&c.text);
            let shown: Vec<String> = (1..4).map(|b| doc.rich(FieldKey::body(b)).content.text).collect();
            assert_eq!(shown, ["let a = *b;", "", "- c"]);
            assert!(doc.blocks.iter().skip(1).all(|b| matches!(&b.kind, Kind::Text(p) if p.style == LineStyle::default())), "{}", c.text);
            assert!(c.text.ends_with(&format!("{nl}end")) && !c.text.replace("\r\n", "").contains(if nl == "\n" { '\r' } else { '\n' }));
        }
        assert!(code_to_text(&Doc::parse("a"), 0).is_none());
    }
}

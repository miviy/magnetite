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
    reading::{decode_pipes, escaped_at, separator_row, table_cells},
    Block, Face, Ink, List, Span, Style,
};
use crate::notes::images::links::{apply, Edit};
use eframe::egui::TextFormat;
use std::{borrow::Cow, ops::Range, rc::Rc};

pub(crate) const BOLD: u8 = 1;
pub(crate) const ITALIC: u8 = 1 << 1;
pub(crate) const STRIKE: u8 = 1 << 2;
pub(crate) const MARK: u8 = 1 << 3;
pub(crate) const CODE: u8 = 1 << 4;
const EMPHASIS: u8 = BOLD | ITALIC | STRIKE | MARK;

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
}

/// [`Attr::link_at`] of a link the editor is making.
pub(crate) const NEW_LINK: u32 = u32::MAX;

impl Attr {
    pub(crate) fn has(&self, mark: u8) -> bool {
        self.marks & mark != 0
    }

    /// Styled `marks` and part of a new link.
    pub(crate) fn new_link(marks: u8, link: Link) -> Attr {
        Attr { marks, link: Some(Rc::new(link)), link_at: NEW_LINK }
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
            && self.text.chars().zip(self.attr.iter().zip(&other.attr)).all(|(c, (a, b))| a.key(c) == b.key(c))
    }

    /// Whether any character has a style or link.
    pub(crate) fn styled(&self) -> bool {
        self.attr.iter().any(|a| a.marks != 0 || a.link.is_some())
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
    /// Links with an empty label: markup that shows nothing.
    empty_links: usize,
    /// Length of the field's source.
    len: usize,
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
            Ink::Marker => {
                if let Some(first) = image.take() {
                    if let Some(dest) = span.text.strip_prefix("](").and_then(|t| t.strip_suffix(')')) {
                        let link = Some(Rc::new(Link::Image(dest.to_owned())));
                        if first == r.content.len() {
                            r.empty_links += 1;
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
                    r.empty_links += 1;
                }
                let attr = Attr { marks: marks & !CODE, link: Some(Rc::new(kind)), link_at: u32::try_from(at).unwrap_or(NEW_LINK - 1) };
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
        self.format(kind, Span { text: "", ink, face })
    }
}

// ---------------------------------------------------------------------------
// Writing Markdown
// ---------------------------------------------------------------------------

/// Escape characters that would otherwise start Markdown.
pub(crate) fn escape_text(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        let next = chars.get(i + 1).copied();
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let escape = match c {
            '\\' | '*' | '_' | '`' | '[' | ']' => true,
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

/// One unit of output: a character, a code span or a link.
enum Atom {
    Char(usize),
    Code(Range<usize>),
    Link(Range<usize>),
}

/// Markdown that reads back as `c`: emphasis nests properly and opens and
/// closes next to visible characters, as the reading rules require.
pub(crate) fn markdown(c: &Content) -> String {
    let chars: Vec<char> = c.text.chars().collect();
    let n = chars.len();
    let mut atoms = Vec::new();
    let mut i = 0;
    while i < n {
        let a = &c.attr[i];
        let mut j = i + 1;
        if a.link.is_some() {
            while j < n && c.attr[j].same_link(a) {
                j += 1;
            }
            atoms.push(Atom::Link(i..j));
        } else if a.has(CODE) {
            while j < n && c.attr[j].link.is_none() && c.attr[j].marks == a.marks {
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
        Atom::Char(i) => *i,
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
    for (k, atom) in atoms.iter().enumerate() {
        let want = emphasis[k];
        close_to(&mut out, &mut open, want);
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
                    '\\' | '*' | '_' | '`' | '[' | ']' => true,
                    '~' | '=' => next == Some(ch) || prev == Some(ch),
                    '<' => chars[i + 1..].starts_with(&['h', 't', 't', 'p']),
                    _ => false,
                };
                if escape {
                    out.push('\\');
                }
                out.push(ch);
            }
            Atom::Code(r) => {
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
                match c.attr.get(r.start).and_then(|a| a.link.as_deref()) {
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
fn escape_line_start(s: &str) -> Cow<'_, str> {
    let body = s.trim_start_matches([' ', '\t']);
    let at = s.len() - body.len();
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    let insert = if digits > 0 && matches!(body.as_bytes().get(digits), Some(b'.' | b')')) {
        Some(at + digits)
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
fn line_prefix(style: LineStyle, number: usize) -> String {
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
fn line_reads_as(line: &str, style: LineStyle, want: &Content, empty_links: usize) -> bool {
    if super::is_fence_line(line) || pictures_line(line) {
        return false;
    }
    if matches!(classify(line).kind, Block::Rule | Block::Table) {
        return false;
    }
    let parts = parse_line(line);
    if parts.style != style {
        return false;
    }
    let rich = parse_inline(&line[parts.content]);
    rich.empty_links <= empty_links && rich.content.same(want)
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
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
    Text(LineParts),
    Rule,
    /// A line of nothing but pictures.
    Image,
    Code(Code),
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
        let mut fence = None;
        let mut i = 0;
        while i < lines.len() {
            let line = &text[lines[i].clone()];
            if fenced_line(line, &mut fence) {
                // Mirrors reading view: the block runs to its closing fence,
                // or until the quote it was opened in ends.
                let depth = fence_depth(fence);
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
                    let lang = line.trim_start().trim_start_matches(['`', '~']).trim().to_owned();
                    Kind::Code(Code { body, has_lines, lang })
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
                            kind: Kind::Table(Table { rows, cols: header }),
                        });
                        i = j;
                        continue;
                    }
                }
                Block::Plain => {
                    if pictures_line(line) {
                        blocks.push(Blk { range: lines[i].clone(), kind: Kind::Image });
                        i += 1;
                        continue;
                    }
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
        Doc { src: text.to_owned(), blocks, newline }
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
            Kind::Rule | Kind::Image => None,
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

    /// The whole note with a field's source replaced by `new` (a cell's
    /// pipes get escaped).
    pub(crate) fn replace_field(&self, key: FieldKey, new: &str) -> String {
        let Some(range) = self.field_range(key) else { return self.src.clone() };
        let b = &self.blocks[key.block];
        let mut out = String::with_capacity(self.src.len() + new.len() + 8);
        match &b.kind {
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
                    let pad = if open_end && encoded.ends_with(char::is_whitespace) {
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
                out.push_str(&self.src[..row.line.start]);
                out.push_str(&new_line);
                out.push_str(&self.src[row.line.end..]);
            }
            Kind::Code(c) if !c.has_lines && !new.is_empty() => {
                // The first code line needs a line of its own, after the
                // opening fence's line break (one ending the note has none).
                out.push_str(&self.src[..range.start]);
                if !self.src[..range.start].ends_with('\n') {
                    out.push_str(self.newline);
                }
                out.push_str(new);
                out.push_str(self.newline);
                out.push_str(&self.src[range.start..]);
            }
            _ => {
                out.push_str(&self.src[..range.start]);
                out.push_str(new);
                out.push_str(&self.src[range.end..]);
            }
        }
        out
    }

    /// The block holding source byte `at` (the last one starting at or
    /// before it).
    pub(crate) fn block_at(&self, at: usize) -> usize {
        self.blocks.partition_point(|b| b.range.start <= at).saturating_sub(1)
    }

    /// Where source byte `at` is, as a field and caret position (or a whole
    /// block for images and dividers).
    pub(crate) fn locate(&self, at: usize) -> Caret {
        let block = self.block_at(at);
        let Some(b) = self.blocks.get(block) else { return Caret::Field(FieldKey::body(0), 0) };
        match &b.kind {
            Kind::Rule | Kind::Image => Caret::Block(block),
            Kind::Table(t) => {
                let row = t.rows.iter().rposition(|r| r.line.start <= at).unwrap_or(0);
                let cells = &t.rows[row].cells;
                let col = cells.iter().rposition(|c| c.start <= at).unwrap_or(0).min(t.cols - 1);
                let key = FieldKey { block, row, col };
                Caret::Field(key, self.rich(key).visible_at(self.field_offset(key, at)))
            }
            _ => {
                let key = FieldKey::body(block);
                let range = self.field_range(key).unwrap_or(at..at);
                if at <= range.start {
                    return Caret::Field(key, 0);
                }
                let rich = self.rich(key);
                Caret::Field(key, rich.visible_at(at.min(range.end) - range.start))
            }
        }
    }

    /// The source byte offset of a caret position.
    pub(crate) fn offset(&self, key: FieldKey, at: usize) -> usize {
        self.source_offset(key, self.rich(key).source_at(at))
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
            Kind::Rule | Kind::Image => None,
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

/// The first candidate that reads as wanted, else `fallback`.
fn choose(cands: impl IntoIterator<Item = String>, ok: impl Fn(&str) -> bool, fallback: String) -> String {
    cands.into_iter().find(|c| ok(c)).unwrap_or(fallback)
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
    let escaped = escape_text(insert);
    let mut out = Vec::with_capacity(spans.len() * 2);
    for text in [insert, escaped.as_str()] {
        for s in &spans {
            out.push(format!("{}{}{}", &src[..s.start], text, &src[s.end..]));
        }
        if escaped == insert {
            break;
        }
    }
    out
}

/// A text line's full source for `want`, keeping `prefix`/`suffix`, trying
/// `cands` (the user's own Markdown) before writing it out again.
fn line_with(prefix: &str, suffix: &str, style: LineStyle, want: &Content, empty_links: usize, cands: Vec<String>) -> String {
    let fallback = cands.first().cloned().unwrap_or_else(|| escape_text(&want.text));
    let fallback = format!("{prefix}{fallback}{suffix}");
    let canonical = markdown(want);
    let started = escape_line_start(&canonical).into_owned();
    let mut all: Vec<String> = cands.into_iter().map(|c| format!("{prefix}{c}{suffix}")).collect();
    all.push(format!("{prefix}{canonical}{suffix}"));
    all.push(format!("{prefix}{started}{suffix}"));
    // A heading's closing hashes can swallow a trailing space.
    all.push(format!("{prefix}{started}"));
    // Plain text, if the styles can't be written.
    all.push(format!("{prefix}{}", escape_line_start(&escape_text(&want.text))));
    choose(all, |line| line_reads_as(line, style, want, empty_links), fallback)
}

/// The content of a cell for `want`, trying `cands` first.
fn cell_with(want: &Content, empty_links: usize, cands: Vec<String>) -> String {
    let fallback = cands.first().cloned().unwrap_or_else(|| escape_text(&want.text));
    let mut all = cands;
    all.push(markdown(want));
    all.push(escape_text(&want.text));
    choose(
        all,
        |c| {
            let encoded = encode_cell(c);
            // Leading spaces and the end padding don't belong to the cell.
            if encoded.starts_with(char::is_whitespace) {
                return false;
            }
            let rich = parse_inline(&decode_pipes(&encoded));
            cell_spans(&format!("|{encoded}|")).len() == 1 && rich.empty_links <= empty_links && rich.content.same(want)
        },
        fallback,
    )
}

/// Write `want` into a field, preferring `cands`.
fn write_field(doc: &Doc, key: FieldKey, want: &Content, empty_links: usize, cands: Vec<String>) -> String {
    match doc.field_kind(key) {
        Some(FieldKind::Line) => {
            let b = &doc.blocks[key.block];
            let Kind::Text(parts) = &b.kind else { return doc.src.clone() };
            let prefix = &doc.src[b.range.start..parts.content.start];
            let suffix = &doc.src[parts.content.end..b.range.end];
            let line = line_with(prefix, suffix, parts.style, want, empty_links, cands);
            format!("{}{}{}", &doc.src[..b.range.start], line, &doc.src[b.range.end..])
        }
        Some(FieldKind::Cell) => doc.replace_field(key, &cell_with(want, empty_links, cands)),
        Some(FieldKind::Literal) => doc.replace_field(key, &want.text),
        None => doc.src.clone(),
    }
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
    let want = want.normalized();
    let src = doc.field_source(key);
    let cands = splices(&rich, &src, &range, insert);
    Change { text: write_field(doc, key, &want, rich.empty_links, cands), caret }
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

/// Replace visible characters `range` with `new` one character for another,
/// each keeping its styles (a change of case). The user's Markdown changes
/// only where those characters are written. When the number of characters
/// changes (ß becomes SS), `new` is typed over the range instead.
pub(crate) fn set_text(doc: &Doc, key: FieldKey, range: Range<usize>, new: &str) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    if new.chars().count() != range.len() || doc.field_kind(key) == Some(FieldKind::Literal) {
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
    Change { text: write_field(doc, key, &want, rich.empty_links, cands), caret: Caret::Field(key, range.end) }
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
    let spots: Vec<Option<(FieldKey, Range<usize>)>> = hits
        .iter()
        .map(|h| match (doc.locate(h.start), doc.locate(h.end)) {
            (Caret::Field(key, a), Caret::Field(kb, b)) if key == kb && a < b => Some((key, a..b)),
            _ => None,
        })
        .collect();
    replace_by_part(&doc, &spots, with).unwrap_or_else(|| replace_one_by_one(doc, &spots, with))
}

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
        let key_in = |key: FieldKey| FieldKey { block: 0, row: part.row, col: key.col };
        for &i in &members {
            let (key, _) = spots[i].as_ref()?;
            let k = key_in(*key);
            if alone.field_kind(k) != doc.field_kind(*key) || !alone.rich(k).content.same(&doc.rich(*key).content) {
                return None;
            }
        }
        let mut now = alone;
        let mut placed = Vec::new();
        // Each match's own edit (on the part as it was), so a drop waiting
        // between two matches of a line keeps its place.
        let mut part_edits = Vec::new();
        for &i in members.iter().rev() {
            let (key, r) = spots[i].as_ref()?;
            let k = key_in(*key);
            let rich = now.rich(k);
            if r.end > rich.len() {
                continue;
            }
            let attr = typing_attr(&rich.content, r);
            let change = edit(&now, k, r.clone(), with, &attr);
            placed.push((i, k, r.start + with.chars().count()));
            compose_edit(&mut part_edits, &now.src, &change.text);
            now = Doc::parse(&change.text);
        }
        // Only the part's own line may change, never the header around it.
        let tail = part.text.len() - part.own.end;
        let new_end = now.src.len().checked_sub(tail)?;
        if new_end < part.own.start || now.src[..part.own.start] != part.text[..part.own.start] || now.src[new_end..] != part.text[part.own.end..] {
            return None;
        }
        let start = part.at.start.checked_add_signed(shift)?;
        for (i, k, at) in placed {
            ends[i] = Some(start + now.offset(k, at).checked_sub(part.own.start)?);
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

/// Each match replaced in the whole note, last first, parsing the note again
/// after each: for parts that don't read the same on their own.
fn replace_one_by_one(mut doc: Doc, spots: &[Option<(FieldKey, Range<usize>)>], with: &str) -> (String, Vec<Option<usize>>, Vec<Edit>) {
    let mut ends = vec![None; spots.len()];
    let mut edits = Vec::new();
    for (i, spot) in spots.iter().enumerate().rev() {
        let Some((key, r)) = spot else { continue };
        let rich = doc.rich(*key);
        if r.end > rich.len() {
            continue;
        }
        let attr = typing_attr(&rich.content, r);
        let change = edit(&doc, *key, r.clone(), with, &attr);
        ends[i] = Some((*key, r.start + with.chars().count()));
        compose_edit(&mut edits, &doc.src, &change.text);
        doc = Doc::parse(&change.text);
    }
    let ends = ends.into_iter().map(|e| e.map(|(key, at)| doc.offset(key, at))).collect();
    (doc.src, ends, edits)
}

/// Add the change from `old` to `new` (what lies between their common start
/// and end) to `edits`, which made `old` from an earlier text: the edits stay
/// sorted, apart and on that earlier text, merging where they meet.
fn compose_edit(edits: &mut Vec<Edit>, old: &str, new: &str) {
    let (changed, into) = differing(old, new);
    let (start, end, new_end) = (changed.start, changed.end, into.end);
    if start == end && start == new_end {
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
        if at > end {
            insert_at = i;
            if first.is_none() {
                first = Some((i, shift, at));
            }
            break;
        }
        if at + e.text.len() >= start {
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
    for a in &mut want.attr[range.clone()] {
        if on {
            a.marks |= mark;
        } else {
            a.marks &= !mark;
        }
    }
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
    Change { text: write_field(doc, key, &want, rich.empty_links, cands), caret: Caret::Field(key, range.end) }
}

/// Link visible characters `range` to `link`, or remove their link. With an
/// empty range, `label` is inserted as the link's text.
pub(crate) fn set_link(doc: &Doc, key: FieldKey, range: Range<usize>, link: Option<Link>, label: &str) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    let mut want = rich.content.clone();
    let link_at = if link.is_some() { NEW_LINK } else { 0 };
    let link = link.map(Rc::new);
    let mut end = range.end;
    if range.is_empty() {
        let mut attr = want.inherit(range.start);
        attr.marks &= !CODE;
        attr.link.clone_from(&link);
        attr.link_at = link_at;
        want.splice(range.clone(), label, &attr);
        end = range.start + label.chars().count();
    } else {
        for a in &mut want.attr[range.clone()] {
            a.link.clone_from(&link);
            a.link_at = link_at;
            a.marks &= !CODE;
        }
    }
    Change { text: write_field(doc, key, &want.normalized(), rich.empty_links, Vec::new()), caret: Caret::Field(key, end) }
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

/// What a copy of visible characters `range` puts on the clipboard: plain
/// text, or Markdown when it has styles or links.
pub(crate) fn copy_text(c: &Content, range: Range<usize>) -> String {
    let part = c.slice(range);
    if part.styled() {
        markdown(&part.normalized())
    } else {
        part.text
    }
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
            let new = format!("{}{}{}", &src[..span.start], flat, &src[span.end..]);
            let at = parse_inline(&new).visible_at(span.start + flat.len());
            Change { text: doc.replace_field(key, &new), caret: Caret::Field(key, at) }
        }
        Some(_) => {
            let pasted = if doc.newline == "\r\n" {
                pasted.replace("\r\n", "\n").replace('\n', "\r\n")
            } else {
                pasted.replace("\r\n", "\n")
            };
            let start = doc.field_range(key).map_or(0, |r| r.start);
            let new = format!("{}{}{}", &src[..span.start], pasted, &src[span.end..]);
            Change { text: doc.replace_field(key, &new), caret: Caret::Source(start + span.start + pasted.len()) }
        }
        None => Change { text: doc.src.clone(), caret: Caret::Source(0) },
    }
}

/// The line `style` gives a line holding `content` (candidates first).
fn render_line(style: LineStyle, number: usize, keep_prefix: Option<&str>, want: &Content, cands: Vec<String>) -> String {
    let prefix = keep_prefix.map_or_else(|| line_prefix(style, number), str::to_owned);
    line_with(&prefix, "", style, want, usize::MAX, cands)
}

/// The number on a numbered list line.
fn list_number(line: &str) -> Option<usize> {
    let body = line.trim_start();
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    body[..digits].parse().ok()
}

/// Enter at visible position `at` of a text line (after deleting `sel`):
/// split it, continuing a list; an empty list item stops the list.
pub(crate) fn split(doc: &Doc, key: FieldKey, sel: Range<usize>, continue_lists: bool) -> Change {
    // Delete the selection first, then split the result.
    if !sel.is_empty() {
        let first = edit(doc, key, sel.clone(), "", &Attr::default());
        let doc2 = Doc::parse(&first.text);
        return split(&doc2, key, sel.start..sel.start, continue_lists);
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

    if style.list.is_some() && n == 0 {
        // An empty item ends the list.
        let caret = Caret::Field(key, 0);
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
    let right = rich.content.slice(at..n);
    let gap = rich.gap(at);
    let left_src = render_line(style, 0, Some(prefix), &left, gap.iter().map(|&p| src[..p].to_owned()).collect());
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
    let right_cands = gap.iter().map(|&p| src[p..].to_owned()).collect();
    let kept = continued_prefix(prefix, style, next, number);
    let right_line = render_line(next, number, kept.as_deref(), &right, right_cands);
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
        let line = render_line(LineStyle::default(), 0, Some(""), &rich.content, vec![src]);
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
            Kind::Rule | Kind::Image => Back::Move(Caret::Block(lower)),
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
            if up_rich.len() == 0 && up_parts.style == LineStyle::default() {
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
            let line = line_with(prefix, suffix, up_parts.style, &want, usize::MAX, vec![raw]);
            let text = format!("{}{}{}", &doc.src[..start], line, &doc.src[low.range.end..]);
            Back::Edit(Change { text, caret: Caret::Field(up_key, at) })
        }
        Kind::Rule | Kind::Image => Back::Move(Caret::Block(upper)),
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
pub(crate) fn plain_line(text: &str) -> String {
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
            let rich = doc.rich(key);
            let shown = &rich.content.text;
            for m in super::matches(shown, query) {
                let first = shown[..m.start].chars().count();
                let last = first + shown[m].chars().count() - 1;
                if let (Some(a), Some(z)) = (rich.src.get(first), rich.src.get(last)) {
                    out.push(doc.source_offset(key, a.start)..doc.source_offset(key, z.end));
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

/// Give a plain line the style of a shortcut typed at its start, dropping
/// the shortcut's characters.
pub(crate) fn apply_shortcut(doc: &Doc, block: usize, style: LineStyle, used: usize) -> Change {
    let key = FieldKey::body(block);
    let rich = doc.rich(key);
    let b = &doc.blocks[block];
    let rest = rich.content.slice(used..rich.len());
    let src = doc.field_source(key);
    let cut = rich.source_at(used).min(src.len());
    let number = list_number(&rich.content.text).unwrap_or(1);
    let line = render_line(style, number, None, &rest, vec![src[cut..].to_owned()]);
    let text = format!("{}{}{}", &doc.src[..b.range.start], line, &doc.src[b.range.end..]);
    Change { text, caret: Caret::Field(key, 0) }
}


/// Table edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableOp {
    /// Insert an empty row before row `n` (rows count the header as 0).
    InsertRow(usize),
    DeleteRow(usize),
    /// Insert an empty column before column `n`.
    InsertCol(usize),
    DeleteCol(usize),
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
        let doc = Doc::parse("**bold**");
        let c = edit(&doc, key, 4..4, " x", &Attr { marks: BOLD, ..Attr::default() });
        assert_eq!(text_of(&c), "**bold x**");
        // A heading's '#' typed as text doesn't make a heading.
        let doc = Doc::parse("");
        let c = edit(&doc, key, 0..0, "# not a heading", &Attr::default());
        assert_eq!(text_of(&c), "\\# not a heading");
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
        let r = rich("plain **bold**");
        assert_eq!(copy_text(&r.content, 0..5), "plain");
        assert_eq!(copy_text(&r.content, 6..10), "**bold**");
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
    fn a_new_column_after_a_backslash_ending_a_row_is_its_own() {
        // The row's last cell ends in a backslash and the row has no closing
        // pipe: a column after it, or the cell alone, gets a separator.
        let text = "| a | b\n| --- | ---\n| x | y\\";
        let y = FieldKey { block: 0, row: 1, col: 1 };
        for (op, want_col) in [(TableOp::InsertCol(2), 1), (TableOp::DeleteCol(0), 0)] {
            let c = table_op(&Doc::parse(text), 0, op).unwrap();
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
        // Edits that meet are merged into one on the earlier text.
        let mut edits = Vec::new();
        compose_edit(&mut edits, "abcdef", "abcXef");
        compose_edit(&mut edits, "abcXef", "aYcXef");
        compose_edit(&mut edits, "aYcXef", "aZZZef");
        assert_eq!(apply("abcdef", &edits), "aZZZef");
        assert_eq!(edits.len(), 1, "{edits:?}");
        compose_edit(&mut edits, "aZZZef", "aZZZef");
        assert_eq!(edits.len(), 1);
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
}

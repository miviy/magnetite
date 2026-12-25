//! Formatted text from the clipboard, as Markdown.
//!
//! Other apps copy formatted text as HTML. This reads what a note can hold
//! (paragraphs, headings, lists, quotes, tables, code, links and text
//! styles) and leaves out the rest.
//!
//! The HTML can come from any web page, so it is untrusted. Nothing in it
//! runs, loads or is looked up: scripts, embedded pages and hidden text are
//! dropped, a picture becomes its description (a link to it, if it has a web
//! address), and only web and e-mail links stay links. Every line is written the way the formatted editor writes
//! one and read back, so text that looks like Markdown stays text. Size,
//! nesting and output are limited; past a limit the caller pastes plain text.
use super::{bare_url, commands, rich, List};
use rich::{Attr, Content, LineStyle, Link, BOLD, CODE, ITALIC, MARK, STRIKE};
use std::{borrow::Cow, ops::Range, rc::Rc};

/// Larger HTML pastes as plain text.
const MAX_HTML: usize = 16 << 20;
/// Elements and pieces of text read.
const MAX_NODES: usize = 2_000_000;
/// Elements inside each other; deeper ones are read as part of the last.
const MAX_DEPTH: usize = 100;
/// List levels that indent further.
const MAX_LEVELS: usize = 10;
/// Longer addresses (often data, not addresses) are left out.
const MAX_URL: usize = 4096;
/// Bytes of text on one line; more isn't something people wrote.
const MAX_LINE: usize = 256 << 10;
/// Characters of a picture's description.
const MAX_ALT: usize = 200;

/// `html` as Markdown lines separated by `\n`, or `None` when it has nothing
/// a note would show differently from `plain`, the same copy as plain text
/// (or can't be read). `cell` asks for one line, for a table cell.
pub(crate) fn markdown(html: &str, plain: &str, cell: bool) -> Option<String> {
    if html.len() > MAX_HTML {
        return None;
    }
    let nodes = parse(html)?;
    let mut w = Writer {
        html,
        nodes: &nodes,
        limit: html.len() * 8 + 4096,
        flat: usize::from(cell),
        ..Writer::default()
    };
    match w.only_code() {
        Only::Source => return None,
        Only::Line(code) => {
            code.chars().for_each(|c| w.put(c));
            w.end_run(&Attr { marks: CODE, ..Attr::default() });
        }
        Only::Other => w.children(0, &Ctx::default()),
    }
    if cell {
        let text = w.take_cell();
        w.out = text;
    } else {
        w.end_line(&Ctx::default());
    }
    // Text that didn't come through (an element misread as hidden, say) is
    // worse than lost styles.
    let whole = w.letters * 2 >= plain.chars().filter(|c| c.is_alphanumeric()).count();
    if !w.formatted || w.failed || !whole || w.out.is_empty() {
        return None;
    }
    // Spaces at the ends keep its words apart from those it goes between.
    let mut out = w.out;
    let space = [' ', '\u{a0}'];
    if plain.starts_with(space) || plain.ends_with(space) {
        let doc = rich::Doc::parse(&out);
        let text = |block: usize| cell || doc.line(block).is_some_and(|p| p.style == LineStyle::default());
        let (before, after) = (plain.starts_with(space) && text(0), plain.ends_with(space) && text(doc.blocks.len() - 1));
        out = format!("{}{out}{}", if before { " " } else { "" }, if after { " " } else { "" });
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Reading HTML
// ---------------------------------------------------------------------------

/// What an element means to a note.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tag {
    #[default]
    Root,
    Text,
    /// No meaning of its own.
    Inline,
    Bold,
    Italic,
    Strike,
    Mark,
    Code,
    Link,
    Sup,
    Sub,
    Quoted,
    Break,
    Image,
    Input,
    /// Starts and ends a line.
    Block,
    /// A block with space around it.
    Para,
    Heading(u8),
    Bullets,
    Numbers,
    Item,
    Terms,
    Term,
    Quote,
    Pre,
    Rule,
    Table,
    /// A table used to lay out a page.
    Layout,
    Rows,
    Row,
    Cell,
    HeadCell,
    Button,
    /// Left out with everything in it.
    Skip,
    /// Left out with everything in it, which isn't HTML.
    Raw,
    /// The tag is left out, its contents are not.
    Bare,
}

impl Tag {
    fn of(name: &str) -> Tag {
        let mut buf = [0; 12];
        match lower(name, &mut buf) {
            "b" | "strong" => Tag::Bold,
            "i" | "em" | "cite" | "var" | "dfn" => Tag::Italic,
            "s" | "strike" | "del" => Tag::Strike,
            "mark" => Tag::Mark,
            "code" | "tt" | "samp" | "kbd" => Tag::Code,
            "a" => Tag::Link,
            "sup" => Tag::Sup,
            "sub" => Tag::Sub,
            "q" => Tag::Quoted,
            "br" => Tag::Break,
            "img" => Tag::Image,
            "input" => Tag::Input,
            "div" | "section" | "article" | "header" | "footer" | "main" | "nav" | "aside" | "address" | "figcaption"
            | "form" | "fieldset" | "legend" | "details" | "summary" | "center" | "hgroup" | "caption" => Tag::Block,
            "p" | "figure" => Tag::Para,
            "h1" => Tag::Heading(1),
            "h2" => Tag::Heading(2),
            "h3" => Tag::Heading(3),
            "h4" => Tag::Heading(4),
            "h5" => Tag::Heading(5),
            "h6" => Tag::Heading(6),
            "ul" | "menu" | "dir" => Tag::Bullets,
            "ol" => Tag::Numbers,
            "li" => Tag::Item,
            "dl" => Tag::Terms,
            "dt" | "dd" => Tag::Term,
            "blockquote" => Tag::Quote,
            "pre" | "listing" => Tag::Pre,
            "hr" => Tag::Rule,
            "table" => Tag::Table,
            "thead" | "tbody" | "tfoot" => Tag::Rows,
            "tr" => Tag::Row,
            "td" => Tag::Cell,
            "th" => Tag::HeadCell,
            "button" => Tag::Button,
            "svg" | "math" | "select" | "datalist" | "object" | "audio" | "video" | "canvas" | "template" | "map" => Tag::Skip,
            "script" | "style" | "title" | "textarea" | "noscript" | "iframe" | "xmp" | "noembed" | "noframes" => Tag::Raw,
            "html" | "head" | "body" | "meta" | "link" | "base" | "col" | "colgroup" | "wbr" | "area" | "embed" | "source"
            | "track" | "param" | "frame" | "frameset" => Tag::Bare,
            _ => Tag::Inline,
        }
    }

    /// Has no contents or closing tag.
    fn empty(self) -> bool {
        matches!(self, Tag::Break | Tag::Image | Tag::Input | Tag::Rule)
    }

    /// Ends an open paragraph.
    fn ends_para(self) -> bool {
        matches!(
            self,
            Tag::Block
                | Tag::Para
                | Tag::Heading(_)
                | Tag::Bullets
                | Tag::Numbers
                | Tag::Item
                | Tag::Terms
                | Tag::Term
                | Tag::Quote
                | Tag::Pre
                | Tag::Rule
                | Tag::Table
        )
    }
}

/// `s` in lowercase ASCII, or nothing when it is longer than any name
/// looked for.
fn lower<'b>(s: &str, buf: &'b mut [u8]) -> &'b str {
    let Some(buf) = buf.get_mut(..s.len()) else { return "" };
    buf.copy_from_slice(s.as_bytes());
    buf.make_ascii_lowercase();
    std::str::from_utf8(buf).unwrap_or_default()
}

/// An element or a piece of text. Links are places in the list of nodes;
/// 0, the root, stands for none.
#[derive(Clone, Copy, Debug, Default)]
struct Node {
    tag: Tag,
    /// The text, or an element's attributes, as written in the HTML.
    raw: (u32, u32),
    first: u32,
    last: u32,
    next: u32,
}

/// The attributes of a tag, from after its name.
struct Attrs<'a> {
    html: &'a str,
    at: usize,
    /// The tag's `>` was found.
    closed: bool,
}

impl<'a> Attrs<'a> {
    fn new(html: &'a str, at: usize) -> Self {
        Self { html, at, closed: false }
    }

    /// From `at` to the first byte `stop` accepts, which `at` moves to.
    fn until(&mut self, stop: impl Fn(u8) -> bool) -> &'a str {
        let rest = &self.html[self.at..];
        let n = rest.bytes().position(stop).unwrap_or(rest.len());
        self.at += n;
        &rest[..n]
    }
}

impl<'a> Iterator for Attrs<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        self.until(|b| !b.is_ascii_whitespace() && b != b'/');
        match self.html.as_bytes().get(self.at) {
            None => return None,
            Some(b'>') => {
                self.at += 1;
                self.closed = true;
                return None;
            }
            // Not a name: skipped, so a malformed tag still ends.
            Some(b'=') => self.at += 1,
            _ => {}
        }
        let name = self.until(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>' | b'='));
        self.until(|b| !b.is_ascii_whitespace());
        if self.html.as_bytes().get(self.at) != Some(&b'=') {
            return Some((name, ""));
        }
        self.at += 1;
        self.until(|b| !b.is_ascii_whitespace());
        let value = match self.html.as_bytes().get(self.at) {
            Some(&quote @ (b'"' | b'\'')) => {
                self.at += 1;
                let value = self.until(|b| b == quote);
                self.at = (self.at + 1).min(self.html.len());
                value
            }
            _ => self.until(|b| b.is_ascii_whitespace() || b == b'>'),
        };
        Some((name, value))
    }
}

/// An element whose closing tag hasn't come yet.
struct Open<'a> {
    node: u32,
    tag: Tag,
    name: &'a str,
}

struct Tree<'a> {
    nodes: Vec<Node>,
    open: Vec<Open<'a>>,
    /// Open elements past [`MAX_DEPTH`], which got no node.
    deeper: usize,
}

impl<'a> Tree<'a> {
    fn add(&mut self, tag: Tag, raw: Range<usize>) -> u32 {
        let id = self.nodes.len() as u32;
        let parent = self.open.last().map_or(0, |o| o.node) as usize;
        self.nodes.push(Node { tag, raw: (raw.start as u32, raw.end as u32), ..Node::default() });
        let last = std::mem::replace(&mut self.nodes[parent].last, id);
        if last == 0 {
            self.nodes[parent].first = id;
        } else {
            self.nodes[last as usize].next = id;
        }
        id
    }

    /// Close the innermost open element `is` accepts, and all in it, unless
    /// one `stop` accepts holds it.
    fn close(&mut self, is: impl Fn(&Open) -> bool, stop: impl Fn(Tag) -> bool) {
        for i in (0..self.open.len()).rev() {
            if is(&self.open[i]) {
                self.open.truncate(i);
                return;
            }
            if stop(self.open[i].tag) {
                return;
            }
        }
    }

    /// Whether `tag`, a table or a row in the innermost one, is open.
    fn inside(&self, tag: Tag) -> bool {
        self.open.iter().rev().map(|o| o.tag).take_while(|t| *t == tag || *t != Tag::Table).any(|t| t == tag)
    }

    fn start(&mut self, tag: Tag, name: &'a str, raw: Range<usize>) {
        if self.deeper > 0 {
            if tag.empty() {
                self.add(tag, raw);
            } else {
                self.deeper += 1;
            }
            return;
        }
        let cell = |t| matches!(t, Tag::Cell | Tag::HeadCell);
        let table = |t| t == Tag::Table;
        // Closing tags HTML lets people leave out.
        if tag.ends_para() {
            self.close(|o| o.name.eq_ignore_ascii_case("p"), |t| cell(t) || table(t));
        }
        match tag {
            Tag::Item => self.close(
                |o| o.tag == Tag::Item,
                |t| cell(t) || matches!(t, Tag::Table | Tag::Bullets | Tag::Numbers | Tag::Quote),
            ),
            Tag::Term => self.close(|o| o.tag == Tag::Term, |t| cell(t) || matches!(t, Tag::Table | Tag::Terms)),
            Tag::Rows | Tag::Row | Tag::Cell | Tag::HeadCell => {
                // A copied part of a table can come without the rest of it.
                if !self.inside(Tag::Table) {
                    self.push(Tag::Table, "table", 0..0);
                }
                self.close(
                    |o| match tag {
                        Tag::Rows => o.tag == Tag::Rows,
                        Tag::Row => o.tag == Tag::Row,
                        _ => cell(o.tag),
                    },
                    |t| match tag {
                        Tag::Rows => t == Tag::Table,
                        Tag::Row => matches!(t, Tag::Table | Tag::Rows),
                        _ => matches!(t, Tag::Table | Tag::Rows | Tag::Row),
                    },
                );
                if cell(tag) && !self.inside(Tag::Row) {
                    self.push(Tag::Row, "tr", 0..0);
                }
            }
            // A table holding tables, or whole blocks of code, lays out a page.
            Tag::Table | Tag::Pre => {
                for o in self.open.iter().filter(|o| o.tag == Tag::Table) {
                    self.nodes[o.node as usize].tag = Tag::Layout;
                }
            }
            _ => {}
        }
        if tag.empty() {
            self.add(tag, raw);
        } else if self.open.len() >= MAX_DEPTH {
            self.deeper = 1;
        } else {
            self.push(tag, name, raw);
        }
    }

    fn push(&mut self, tag: Tag, name: &'a str, raw: Range<usize>) {
        let node = self.add(tag, raw);
        self.open.push(Open { node, tag, name });
    }

    fn end(&mut self, name: &str) {
        let tag = Tag::of(name);
        if matches!(tag, Tag::Bare | Tag::Raw) || tag.empty() {
            return;
        }
        if self.deeper > 0 {
            self.deeper -= 1;
            return;
        }
        let in_table = matches!(tag, Tag::Table | Tag::Rows | Tag::Row | Tag::Cell | Tag::HeadCell);
        self.close(
            |o| o.name.eq_ignore_ascii_case(name),
            |t| t == Tag::Table || !in_table && matches!(t, Tag::Cell | Tag::HeadCell),
        );
    }
}

/// The elements and text of `html`: what a browser would make of it, near
/// enough for text another app wrote. Every byte is looked at once.
fn parse(html: &str) -> Option<Vec<Node>> {
    let bytes = html.as_bytes();
    let mut tree = Tree { nodes: vec![Node::default()], open: Vec::new(), deeper: 0 };
    let mut at = 0;
    while at < bytes.len() {
        if tree.nodes.len() > MAX_NODES {
            return None;
        }
        // A `<` only starts a tag right before a letter, `/`, `!` or `?`.
        let mut from = at;
        let tag = loop {
            match html[from..].find('<').map(|n| from + n) {
                Some(i) if bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?')) => break i,
                Some(i) => from = i + 1,
                None => break bytes.len(),
            }
        };
        if at < tag {
            tree.add(Tag::Text, at..tag);
        }
        let rest = &html[tag..];
        let after = |end: &str| rest.find(end).map_or(html.len(), |n| tag + n + end.len());
        if let Some(comment) = rest.strip_prefix("<!--") {
            at = comment.find("-->").map_or(html.len(), |n| tag + n + 7);
            continue;
        }
        let closing = rest.starts_with("</");
        let name = &html[(tag + 1 + usize::from(closing)).min(html.len())..];
        let name = &name[..name.bytes().position(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>')).unwrap_or(name.len())];
        if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
            at = after(">");
            continue;
        }
        let start = tag + 1 + usize::from(closing) + name.len();
        let mut attrs = Attrs::new(html, start);
        while attrs.next().is_some() {}
        if !attrs.closed {
            break;
        }
        at = attrs.at;
        if closing {
            tree.end(name);
            continue;
        }
        match Tag::of(name) {
            Tag::Bare => {}
            // Runs to its closing tag, whatever is in it.
            Tag::Raw => loop {
                let Some(n) = html[at..].find("</") else {
                    at = html.len();
                    break;
                };
                at += n + 2;
                let is_end = html.as_bytes()[at..].get(..name.len()).is_some_and(|s| s.eq_ignore_ascii_case(name.as_bytes()));
                if is_end {
                    at = html[at..].find('>').map_or(html.len(), |n| at + n + 1);
                    break;
                }
            },
            // `<path/>` and the like, in what is left out anyway. Elsewhere
            // HTML gives the slash no meaning.
            kind if html[..at].ends_with("/>") && (kind == Tag::Skip || tree.open.iter().any(|o| o.tag == Tag::Skip)) => {}
            kind => tree.start(kind, name, start..at),
        }
    }
    Some(tree.nodes)
}

/// Calls `each` with the characters of `s`, its entities read.
fn decode(s: &str, mut each: impl FnMut(char)) {
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        rest[..at].chars().for_each(&mut each);
        rest = &rest[at..];
        let end = rest.bytes().take(12).position(|b| b == b';');
        match end.and_then(|end| Some((end, entity(&rest[1..end])?))) {
            Some((end, c)) => {
                each(c);
                rest = &rest[end + 1..];
            }
            None => {
                each('&');
                rest = &rest[1..];
            }
        }
    }
    rest.chars().for_each(each);
}

fn decoded(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return s.into();
    }
    let mut out = String::with_capacity(s.len());
    decode(s, |c| out.push(c));
    out.into()
}

/// The names of the characters from U+00A0, in order.
const LATIN: &str = "nbsp iexcl cent pound curren yen brvbar sect uml copy ordf laquo not shy reg macr deg plusmn sup2 sup3 acute \
    micro para middot cedil sup1 ordm raquo frac14 frac12 frac34 iquest Agrave Aacute Acirc Atilde Auml Aring AElig Ccedil \
    Egrave Eacute Ecirc Euml Igrave Iacute Icirc Iuml ETH Ntilde Ograve Oacute Ocirc Otilde Ouml times Oslash Ugrave Uacute \
    Ucirc Uuml Yacute THORN szlig agrave aacute acirc atilde auml aring aelig ccedil egrave eacute ecirc euml igrave iacute \
    icirc iuml eth ntilde ograve oacute ocirc otilde ouml divide oslash ugrave uacute ucirc uuml yacute thorn yuml";

/// Bytes 0x80 to 0x9F as Windows has them, which numbered entities use.
const WINDOWS: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";

/// The character `&name;` stands for.
fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let n = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        return match n {
            0x80..=0x9f => WINDOWS.chars().nth(n as usize - 0x80),
            n => char::from_u32(n),
        };
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "sbquo" => '‚',
        "ldquo" => '“',
        "rdquo" => '”',
        "bdquo" => '„',
        "lsaquo" => '‹',
        "rsaquo" => '›',
        "bull" => '•',
        "trade" => '™',
        "euro" => '€',
        "ensp" | "emsp" | "thinsp" => ' ',
        "zwnj" => '\u{200c}',
        "zwj" => '\u{200d}',
        "larr" => '←',
        "uarr" => '↑',
        "rarr" => '→',
        "darr" => '↓',
        "harr" => '↔',
        "rArr" => '⇒',
        "minus" => '−',
        "ne" => '≠',
        "le" => '≤',
        "ge" => '≥',
        "asymp" => '≈',
        "infin" => '∞',
        "radic" => '√',
        "sum" => '∑',
        "check" => '✓',
        "OElig" => 'Œ',
        "oelig" => 'œ',
        "Scaron" => 'Š',
        "scaron" => 'š',
        "Yuml" => 'Ÿ',
        _ => return LATIN.split_ascii_whitespace().position(|n| n == name).and_then(|i| char::from_u32(0xa0 + i as u32)),
    })
}

// ---------------------------------------------------------------------------
// Attributes
// ---------------------------------------------------------------------------

/// What an element's attributes and inline styles say about it.
#[derive(Debug, Default)]
struct Look<'a> {
    hidden: bool,
    bold: Option<bool>,
    italic: Option<bool>,
    strike: bool,
    mark: bool,
    /// Whether spaces and line breaks show as written.
    pre: Option<bool>,
    mono: bool,
    /// Whether there is space above and below.
    top: Option<bool>,
    bottom: Option<bool>,
    borderless: bool,
    class: &'a str,
    href: &'a str,
    src: &'a str,
    alt: &'a str,
    role: &'a str,
    checkbox: bool,
    checked: bool,
    cols: usize,
    rows: usize,
    /// A list's first number, or an item's.
    number: Option<usize>,
    /// How far Slack indents a list.
    indent: Option<usize>,
    /// The level of a list item Word writes as a paragraph.
    word_level: Option<usize>,
    /// The bullet or number Word writes before such an item.
    word_marker: bool,
}

/// A length of more than half a line, in CSS units.
fn spaced(value: &str) -> Option<bool> {
    let unit = value.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'));
    let n: f32 = value[..value.len() - unit.len()].parse().ok()?;
    let points = match unit {
        "" | "px" => 0.75,
        "pt" => 1.0,
        "in" => 72.0,
        "cm" => 28.3,
        "mm" => 2.83,
        "em" | "rem" => 12.0,
        _ => return None,
    };
    Some(n * points > 7.0)
}

/// Whether a CSS colour stands out the way a highlighter does: bright, and
/// not a shade of grey.
fn highlights(value: &str) -> bool {
    let rgb = if let Some(hex) = value.strip_prefix('#') {
        let digits: Option<Vec<u32>> = hex.chars().map(|c| c.to_digit(16)).collect();
        match digits.as_deref() {
            Some([r, g, b]) => [r * 17, g * 17, b * 17],
            Some([r1, r0, g1, g0, b1, b0]) => [r1 * 16 + r0, g1 * 16 + g0, b1 * 16 + b0],
            _ => return false,
        }
    } else if let Some(args) = value.strip_prefix("rgb") {
        let mut n = args.split(|c: char| !c.is_ascii_digit() && c != '.').filter(|s| !s.is_empty()).map(|s| s.parse::<f32>().unwrap_or(0.0));
        let mut next = || n.next().unwrap_or(0.0) as u32;
        let rgb = [next(), next(), next()];
        if n.next().is_some_and(|alpha| alpha < 0.3) {
            return false;
        }
        rgb
    } else {
        return matches!(
            value.split_ascii_whitespace().next(),
            Some("yellow" | "lime" | "aqua" | "cyan" | "fuchsia" | "magenta" | "gold" | "orange" | "pink" | "lightgreen" | "lightblue")
        );
    };
    let (max, min) = (rgb.iter().max().copied().unwrap_or(0), rgb.iter().min().copied().unwrap_or(0));
    max >= 200 && max - min >= 60
}

impl<'a> Look<'a> {
    fn of(raw: &'a str) -> Look<'a> {
        let mut look = Look { cols: 1, rows: 1, ..Look::default() };
        for (name, value) in Attrs::new(raw, 0) {
            let mut buf = [0; 16];
            let count = || value.trim().parse::<usize>().ok();
            match lower(name, &mut buf) {
                "style" => look.style(&decoded(value)),
                "class" => {
                    look.class = value;
                    // Written for screen readers, never shown.
                    look.hidden |= look.has_class("sr-only") || look.has_class("visually-hidden");
                }
                "hidden" => look.hidden = true,
                "href" => look.href = value,
                "src" => look.src = value,
                "alt" => look.alt = value,
                "role" => look.role = value,
                "type" => look.checkbox = value.eq_ignore_ascii_case("checkbox"),
                "checked" => look.checked = true,
                "aria-checked" => look.checked = value == "true",
                "colspan" => look.cols = count().unwrap_or(1).clamp(1, 1000),
                "rowspan" => look.rows = count().unwrap_or(1).clamp(1, 1000),
                "start" | "value" => look.number = count().filter(|n| *n < 1_000_000_000),
                "data-indent" => look.indent = count(),
                _ => {}
            }
        }
        look
    }

    fn has_class(&self, class: &str) -> bool {
        self.class.split_ascii_whitespace().any(|c| c == class)
    }

    fn style(&mut self, css: &str) {
        // A page's own look, which a browser spells out on what it copies,
        // is no highlight.
        let mut computed = false;
        for rule in css.split(';') {
            let Some((name, value)) = rule.split_once(':') else { continue };
            let mut buf = [0; 32];
            let name = lower(name.trim(), &mut buf);
            if name.is_empty() {
                continue;
            }
            let value = value.trim().to_ascii_lowercase();
            let value = value.trim_end_matches("!important").trim_end();
            match name {
                "display" => self.hidden |= value == "none",
                "visibility" => self.hidden |= value == "hidden",
                "mso-hide" => self.hidden |= value == "all",
                "font-weight" => {
                    self.bold = match value {
                        "bold" | "bolder" => Some(true),
                        "normal" | "lighter" => Some(false),
                        n => n.parse::<f32>().ok().map(|n| n >= 600.0),
                    }
                }
                "font-style" => self.italic = Some(value.starts_with("italic") || value.starts_with("oblique")),
                "text-decoration" | "text-decoration-line" => self.strike |= value.contains("line-through"),
                "background" | "background-color" | "mso-highlight" => self.mark = highlights(value),
                "white-space" => self.pre = Some(value.starts_with("pre") || value == "break-spaces"),
                "font-family" => {
                    self.mono = ["mono", "courier", "consolas", "menlo", "monaco"].iter().any(|f| value.contains(f));
                }
                "margin" => {
                    let sides: Vec<&str> = value.split_ascii_whitespace().collect();
                    self.top = sides.first().and_then(|v| spaced(v));
                    self.bottom = sides.get(2).or(sides.first()).and_then(|v| spaced(v));
                }
                "margin-top" => self.top = spaced(value),
                "margin-bottom" => self.bottom = spaced(value),
                "border" => self.borderless = value.starts_with("none"),
                "mso-list" => {
                    self.word_marker = value == "ignore";
                    self.word_level = value.split_once("level").and_then(|(_, n)| {
                        let digits = n.bytes().take_while(u8::is_ascii_digit).count();
                        n[..digits].parse().ok()
                    });
                }
                "-webkit-text-stroke-width" => computed = true,
                _ => {}
            }
        }
        self.mark &= !computed;
    }

    /// The programming language a code block's class names.
    fn language(&self) -> Option<&'a str> {
        self.class
            .split_ascii_whitespace()
            .find_map(|c| ["language-", "lang-", "highlight-source-"].iter().find_map(|p| c.strip_prefix(p)))
            .filter(|l| l.len() <= 30 && !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-#._".contains(&b)))
    }
}

/// An address a link may keep: a web page or an e-mail address, written so
/// it can't end the link or read as other Markdown.
fn address(href: &str) -> Option<String> {
    let mut url: String = decoded(href).trim().chars().filter(|c| !c.is_control() && !invisible(*c)).collect();
    if url.len() > MAX_URL {
        return None;
    }
    let scheme = ["https://", "http://", "mailto:"]
        .into_iter()
        .find(|s| url.len() > s.len() && url.as_bytes()[..s.len()].eq_ignore_ascii_case(s.as_bytes()))?;
    url.replace_range(..scheme.len(), scheme);
    Some(destination(&url))
}

/// `url` with everything in it that could end the link or start other
/// Markdown percent-encoded.
fn destination(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in commands::link_dest(url).chars() {
        match c {
            '\\' => out.push_str("%5C"),
            '`' => out.push_str("%60"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            c if c.is_whitespace() => out.push_str("%20"),
            c => out.push(c),
        }
    }
    out
}

/// Characters that show nothing or reorder the text around them.
fn invisible(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{200b}' | '\u{2060}' | '\u{feff}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{fffc}')
}

// ---------------------------------------------------------------------------
// Writing Markdown
// ---------------------------------------------------------------------------

/// What the elements around a piece of text make of it.
#[derive(Clone, Default)]
struct Ctx {
    attr: Attr,
    pre: bool,
    heading: u8,
    quote: bool,
    /// Lists around it.
    levels: usize,
    /// Where the markers of the list around it go, and what is under them.
    marker: usize,
    indent: usize,
}

/// A whole copy that is only code.
enum Only {
    /// From a code editor: its text is the code, or Markdown, itself.
    Source,
    /// Part of a line of a page's code block.
    Line(String),
    Other,
}

#[derive(Default)]
struct Writer<'a> {
    html: &'a str,
    nodes: &'a [Node],
    out: String,
    limit: usize,
    failed: bool,
    /// Something was written that plain text wouldn't show.
    formatted: bool,
    letters: usize,
    /// The line being read: its text and where each style in it ends.
    /// Spaces HTML gives no width past the first are never added; ones it
    /// does stay non-breaking until the line is written.
    text: String,
    runs: Vec<(usize, Attr)>,
    /// Inside what must stay on one line.
    flat: usize,
    /// Space due before the next line, and empty lines written as such.
    gap: bool,
    blanks: usize,
    /// The marker of a list item that has no text yet.
    item: Option<(LineStyle, usize)>,
    /// The next number of each list around, `None` for bullets.
    lists: Vec<Option<usize>>,
    /// Where the contents of the last item at each of Word's levels go.
    word: [usize; MAX_LEVELS],
    /// The number of that item, 0 for none.
    counted: [usize; MAX_LEVELS],
    quoted: bool,
    language: &'a str,
    links: u32,
}

impl<'a> Writer<'a> {
    fn raw(&self, id: u32) -> &'a str {
        let (start, end) = self.nodes[id as usize].raw;
        &self.html[start as usize..end as usize]
    }

    fn look(&self, id: u32) -> Look<'a> {
        Look::of(self.raw(id))
    }

    fn inside(&self, id: u32) -> impl Iterator<Item = (u32, Tag)> + 'a {
        let nodes = self.nodes;
        let some = |id: u32| (id != 0).then_some(id);
        std::iter::successors(some(nodes[id as usize].first), move |&c| some(nodes[c as usize].next))
            .map(move |c| (c, nodes[c as usize].tag))
    }

    fn blank(&self, id: u32) -> bool {
        self.nodes[id as usize].tag == Tag::Text && self.raw(id).trim().is_empty()
    }

    /// Whether everything copied is one piece of code.
    fn only_code(&mut self) -> Only {
        let mut id = 0;
        let mut language = false;
        loop {
            let mut inner = self.inside(id).filter(|(c, _)| !self.blank(*c));
            let (Some((only, tag)), None) = (inner.next(), inner.next()) else { return Only::Other };
            let look = self.look(only);
            language |= look.language().is_some();
            match tag {
                Tag::Pre => {
                    let code = self.inside(only).any(|(_, t)| t == Tag::Code);
                    if !code && !language && look.language().is_none() {
                        return Only::Source;
                    }
                    let text = self.code(only);
                    return if text.contains('\n') { Only::Other } else { Only::Line(text) };
                }
                Tag::Block | Tag::Inline if look.pre == Some(true) && look.mono => return Only::Source,
                Tag::Block | Tag::Inline => id = only,
                _ => return Only::Other,
            }
        }
    }

    // -- Text ---------------------------------------------------------------

    /// Add the text `raw`, HTML with no tags.
    fn put_text(&mut self, raw: &str, ctx: &Ctx) {
        if ctx.pre {
            decode(raw, |c| match c {
                '\r' => {}
                '\n' => {
                    self.end_run(&ctx.attr);
                    self.line_break(ctx);
                }
                c => self.put(c),
            });
        } else {
            decode(raw, |c| match c {
                ' ' | '\t' | '\n' | '\r' | '\x0c' => self.space(),
                c => self.put(c),
            });
        }
        self.end_run(&ctx.attr);
    }

    fn put(&mut self, c: char) {
        match c {
            '\u{2028}' | '\u{2029}' => self.space(),
            '\t' => self.text.push(c),
            c if c.is_control() || invisible(c) => {}
            c => {
                self.letters += usize::from(c.is_alphanumeric());
                self.text.push(c);
            }
        }
    }

    /// A space that joins the ones before it.
    fn space(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with(' ') {
            self.text.push(' ');
        }
    }

    /// Style the text added since the last call `attr`.
    fn end_run(&mut self, attr: &Attr) {
        let end = self.text.len();
        match self.runs.last_mut() {
            Some((at, _)) if *at == end => {}
            Some((at, last)) if last == attr => *at = end,
            None if end == 0 => {}
            _ => self.runs.push((end, attr.clone())),
        }
    }

    // -- Elements -----------------------------------------------------------

    fn children(&mut self, id: u32, ctx: &Ctx) {
        for (child, _) in self.inside(id) {
            if self.failed {
                return;
            }
            self.node(child, ctx);
        }
    }

    fn node(&mut self, id: u32, ctx: &Ctx) {
        let tag = self.nodes[id as usize].tag;
        if tag == Tag::Text {
            return self.put_text(self.raw(id), ctx);
        }
        let look = self.look(id);
        if look.hidden {
            return;
        }
        let mut inner = ctx.clone();
        let marks = &mut inner.attr.marks;
        *marks |= match tag {
            Tag::Bold => BOLD,
            Tag::Italic => ITALIC,
            Tag::Strike => STRIKE,
            Tag::Mark => MARK,
            Tag::Code => CODE,
            _ => 0,
        };
        for (on, mark) in [(look.bold, BOLD), (look.italic, ITALIC)] {
            match on {
                Some(true) => *marks |= mark,
                Some(false) => *marks &= !mark,
                None => {}
            }
        }
        if look.strike {
            *marks |= STRIKE;
        }
        if look.mark && matches!(tag, Tag::Inline | Tag::Bold | Tag::Italic) {
            *marks |= MARK;
        }
        if ctx.heading > 0 {
            // How headings look anyway.
            *marks &= !BOLD;
        }
        if !super::highlighting() {
            *marks &= !MARK;
        }
        inner.pre = look.pre.unwrap_or(ctx.pre);
        match tag {
            Tag::Inline | Tag::Bold | Tag::Italic | Tag::Strike | Tag::Mark | Tag::Code => {
                // Word's own bullet or number: the item has one already.
                if !look.word_marker {
                    self.children(id, &inner);
                }
            }
            Tag::Link => {
                if let Some(url) = address(look.href) {
                    self.links += 1;
                    inner.attr.link = Some(Rc::new(Link::Url(url)));
                    inner.attr.link_at = self.links;
                }
                self.children(id, &inner);
            }
            Tag::Sup | Tag::Sub => self.raised(id, tag, &inner),
            Tag::Quoted => {
                self.put_text("“", &inner);
                self.children(id, &inner);
                self.put_text("”", &inner);
            }
            Tag::Break => self.line_break(ctx),
            Tag::Image => self.image(&look, &inner),
            // Skipped except where it is the title of a folded section.
            Tag::Button if ctx.heading == 0 => {}
            Tag::Block | Tag::Para | Tag::Terms | Tag::Term | Tag::Button | Tag::Root => {
                let language = self.language;
                if let Some(l) = look.language() {
                    self.language = l;
                }
                match look.word_level.filter(|_| self.flat == 0) {
                    Some(level) => self.word_item(id, level, &inner),
                    None if look.has_class("MsoTitle") => self.heading(id, 1, &look, ctx, &inner),
                    None => {
                        let space = matches!(tag, Tag::Para | Tag::Terms);
                        self.block(ctx, &inner, look.top.unwrap_or(space), look.bottom.unwrap_or(space), |w| w.children(id, &inner));
                    }
                }
                self.language = language;
            }
            Tag::Heading(level) => self.heading(id, level, &look, ctx, &inner),
            Tag::Bullets | Tag::Numbers => self.list(id, tag, &look, ctx, inner),
            Tag::Item => self.list_item(id, &look, ctx, inner),
            // Some apps indent with a quote that has no line beside it. In a
            // list a line can't be both.
            Tag::Quote if look.borderless || self.item.is_some() || self.flat > 0 => {
                self.block(ctx, &inner, false, false, |w| w.children(id, &inner));
            }
            Tag::Quote => {
                inner = Ctx { attr: inner.attr, pre: inner.pre, quote: true, ..Ctx::default() };
                self.formatted = true;
                self.block(ctx, &inner, true, true, |w| w.children(id, &inner));
            }
            Tag::Pre if self.flat > 0 => self.children(id, &inner),
            Tag::Pre => self.code_block(id, &look, ctx),
            Tag::Rule => {
                self.end_line(ctx);
                if self.flat == 0 {
                    self.formatted = true;
                    self.gap = true;
                    self.item = None;
                    self.write("---", false);
                    self.gap = true;
                }
            }
            Tag::Table if self.flat == 0 && !matches!(look.role, "presentation" | "none") => self.table(id, ctx, &inner),
            Tag::Table | Tag::Layout | Tag::Rows | Tag::Row => self.children(id, &inner),
            Tag::Cell | Tag::HeadCell => self.block(ctx, &inner, false, false, |w| w.children(id, &inner)),
            Tag::Text | Tag::Input | Tag::Skip | Tag::Raw | Tag::Bare => {}
        }
    }

    /// What `f` writes, on lines of its own.
    fn block(&mut self, outer: &Ctx, inner: &Ctx, top: bool, bottom: bool, f: impl FnOnce(&mut Self)) {
        self.end_line(outer);
        // Lists keep their items together.
        self.gap |= top && inner.levels == 0;
        f(self);
        self.end_line(inner);
        self.gap |= bottom && inner.levels == 0;
    }

    fn heading(&mut self, id: u32, level: u8, look: &Look, outer: &Ctx, inner: &Ctx) {
        let mut ctx = Ctx { heading: level, ..inner.clone() };
        ctx.attr.marks &= !BOLD;
        self.end_line(outer);
        self.gap |= look.top.unwrap_or(true) && ctx.levels == 0;
        self.flat += 1;
        self.children(id, &ctx);
        self.flat -= 1;
        self.end_line(&ctx);
        self.gap |= look.bottom.unwrap_or(true) && ctx.levels == 0;
    }

    /// Text above or below the line. Digits and signs have characters of
    /// their own, so 10³ doesn't turn into 103.
    fn raised(&mut self, id: u32, tag: Tag, ctx: &Ctx) {
        let mut children = self.inside(id);
        if let (Some((text, Tag::Text)), None) = (children.next(), children.next()) {
            let (from, to) = if tag == Tag::Sup { ("0123456789+-−", "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁻") } else { ("0123456789+-−", "₀₁₂₃₄₅₆₇₈₉₊₋₋") };
            let small: Option<String> =
                self.raw(text).trim().chars().map(|c| from.chars().zip(to.chars()).find(|(f, _)| *f == c).map(|(_, t)| t)).collect();
            if let Some(small) = small {
                return self.put_text(&small, ctx);
            }
        }
        self.children(id, ctx);
    }

    /// A picture is never loaded: its description takes its place, linked
    /// to the picture when that is on the web.
    fn image(&mut self, look: &Look, ctx: &Ctx) {
        let alt: String = decoded(look.alt).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_ALT).collect();
        if alt.is_empty() {
            return;
        }
        let emoji = alt.chars().count() <= 8 && !alt.is_ascii();
        let url = address(look.src);
        if !emoji && url.is_none() {
            return;
        }
        let mut attr = ctx.attr.clone();
        if let Some(url) = url.filter(|_| !emoji && attr.link.is_none()) {
            self.links += 1;
            attr.link = Some(Rc::new(Link::Url(url)));
            attr.link_at = self.links;
        }
        alt.chars().for_each(|c| self.put(c));
        self.end_run(&attr);
    }

    // -- Lists --------------------------------------------------------------

    fn list(&mut self, id: u32, tag: Tag, look: &Look, outer: &Ctx, mut ctx: Ctx) {
        self.end_line(outer);
        let numbers = tag == Tag::Numbers;
        // An item holding nothing but a list is that list.
        ctx.marker = match self.item.take() {
            Some((style, _)) => style.indent,
            None if ctx.levels >= MAX_LEVELS => ctx.marker,
            None => ctx.indent,
        };
        if let Some(n) = look.indent.filter(|_| ctx.levels == 0) {
            ctx.marker += 2 * n.min(MAX_LEVELS);
        }
        // Lists right inside a list go under its last item.
        ctx.indent = ctx.marker + if numbers { 3 } else { 2 };
        let space = ctx.levels == 0 && look.indent.is_none_or(|n| n == 0);
        ctx.levels += 1;
        self.gap |= space && look.top.unwrap_or(true);
        self.lists.push(numbers.then(|| look.number.unwrap_or(1)));
        self.children(id, &ctx);
        self.lists.pop();
        self.item = None;
        self.end_line(&ctx);
        self.gap |= space && look.bottom.unwrap_or(true);
    }

    fn list_item(&mut self, id: u32, look: &Look, outer: &Ctx, mut ctx: Ctx) {
        self.end_line(outer);
        if ctx.levels == 0 {
            // Copied without its list.
            ctx.levels = 1;
            ctx.marker = ctx.indent;
        }
        let task = if look.role == "checkbox" { Some(look.checked) } else { self.checkbox(id, 3) };
        let mut style = LineStyle { indent: ctx.marker, ..LineStyle::default() };
        let mut number = 1;
        match (task, self.lists.last_mut()) {
            (Some(checked), _) => {
                style.list = Some(List::Task);
                style.checked = checked;
                ctx.indent = ctx.marker + 2;
            }
            (None, Some(Some(next))) => {
                style.list = Some(List::Number);
                number = look.number.unwrap_or(*next);
                *next = number + 1;
                ctx.indent = ctx.marker + digits(number) + 2;
            }
            _ => {
                style.list = Some(List::Bullet);
                ctx.indent = ctx.marker + 2;
            }
        }
        if self.flat == 0 {
            self.item = Some((style, number));
        }
        self.children(id, &ctx);
        self.end_line(&ctx);
        self.item = None;
    }

    /// Whether an item starts with a checkbox, and that is checked.
    fn checkbox(&self, id: u32, depth: usize) -> Option<bool> {
        let (first, tag) = self.inside(id).find(|(c, _)| !self.blank(*c))?;
        match tag {
            Tag::Input => {
                let look = self.look(first);
                look.checkbox.then_some(look.checked)
            }
            Tag::Inline | Tag::Block | Tag::Para if depth > 0 => self.checkbox(first, depth - 1),
            _ => None,
        }
    }

    /// Word writes a list item as a paragraph that says its level and spells
    /// out its bullet or number.
    fn word_item(&mut self, id: u32, level: usize, ctx: &Ctx) {
        let level = level.clamp(1, MAX_LEVELS) - 1;
        let marker = self.word_marker(id, 4).unwrap_or_default();
        let number = item_number(&marker, self.counted[level]);
        self.counted[level] = number.unwrap_or(0);
        self.counted[level + 1..].fill(0);
        // Leaving a level, or coming to one that was never entered.
        let marker = if level == 0 { 0 } else { self.word[level - 1] };
        let width = number.map_or(2, |n| digits(n) + 2);
        self.word[level..].fill(marker + width);
        let list = if number.is_some() { List::Number } else { List::Bullet };
        let ctx = Ctx { levels: 1, marker, indent: marker + width, ..ctx.clone() };
        self.end_line(&ctx);
        self.item = Some((LineStyle { list: Some(list), indent: marker, ..LineStyle::default() }, number.unwrap_or(1)));
        self.children(id, &ctx);
        self.end_line(&ctx);
        self.item = None;
    }

    fn word_marker(&self, id: u32, depth: usize) -> Option<String> {
        // A bold or italic item's number is inside its styles.
        let within = |tag| matches!(tag, Tag::Inline | Tag::Bold | Tag::Italic | Tag::Strike | Tag::Mark);
        self.inside(id).filter(|(_, tag)| within(*tag)).find_map(|(c, _)| {
            if self.look(c).word_marker {
                let mut text = String::new();
                self.code_text(c, &mut text);
                return Some(text.trim_matches(['\u{a0}', ' ', '\n']).to_owned());
            }
            depth.checked_sub(1).and_then(|depth| self.word_marker(c, depth))
        })
    }

    // -- Code ---------------------------------------------------------------

    /// The text of element `id` as written, one line per block.
    fn code_text(&self, id: u32, out: &mut String) {
        for (child, tag) in self.inside(id) {
            let line = matches!(tag, Tag::Block | Tag::Para | Tag::Row | Tag::Item);
            if line && !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            match tag {
                Tag::Text => decode(self.raw(child), |c| match c {
                    '\u{a0}' => out.push(' '),
                    '\n' | '\t' => out.push(c),
                    c if c.is_control() || invisible(c) => {}
                    c => out.push(c),
                }),
                Tag::Break => out.push('\n'),
                Tag::Button | Tag::Skip | Tag::Image | Tag::Input => {}
                _ if self.look(child).hidden => {}
                _ => self.code_text(child, out),
            }
            if line && !out.ends_with('\n') {
                out.push('\n');
            }
        }
    }

    /// The code in a `<pre>`, without the empty lines around it.
    fn code(&self, id: u32) -> String {
        let mut text = String::new();
        self.code_text(id, &mut text);
        let end = text.trim_end().len();
        text.truncate(end);
        let start = text.len() - text.trim_start_matches('\n').len();
        text.drain(..start);
        text
    }

    fn code_block(&mut self, id: u32, look: &Look<'a>, ctx: &Ctx) {
        self.end_line(ctx);
        let text = self.code(id);
        if text.is_empty() {
            return;
        }
        let inner = self.inside(id).find(|(_, t)| *t == Tag::Code).and_then(|(c, _)| self.look(c).language());
        let language = look.language().or(inner).unwrap_or(self.language);
        self.letters += text.chars().filter(|c| c.is_alphanumeric()).count();
        self.formatted = true;
        self.item = None;
        // Longer than any run of backticks in the code.
        let mut run = 0;
        let longest = text.bytes().map(|b| { run = if b == b'`' { run + 1 } else { 0 }; run }).max().unwrap_or(0);
        let fence = "`".repeat((longest + 1).max(3));
        self.gap |= ctx.levels == 0;
        let prefix = if ctx.quote { "> " } else { "" };
        self.write(&format!("{prefix}{fence}{language}"), ctx.quote);
        for line in text.split('\n') {
            self.write(&format!("{prefix}{line}"), ctx.quote);
        }
        self.write(&format!("{prefix}{fence}"), ctx.quote);
        self.gap |= ctx.levels == 0;
    }

    // -- Tables -------------------------------------------------------------

    /// The rows of table `id`, whether or not they are in a group.
    fn rows(&self, id: u32, out: &mut Vec<u32>) {
        for (child, tag) in self.inside(id) {
            match tag {
                Tag::Row if !self.look(child).hidden => out.push(child),
                Tag::Rows => self.rows(child, out),
                _ => {}
            }
        }
    }

    fn table(&mut self, id: u32, outer: &Ctx, ctx: &Ctx) {
        self.end_line(outer);
        let mut rows = Vec::new();
        self.rows(id, &mut rows);
        let cells = |w: &Self, row: u32| -> Vec<(u32, Tag, usize, usize)> {
            w.inside(row)
                .filter(|(_, t)| matches!(t, Tag::Cell | Tag::HeadCell))
                .map(|(c, t)| (c, t, w.look(c)))
                .filter(|(.., look)| !look.hidden)
                .map(|(c, t, look)| (c, t, look.cols, look.rows))
                .collect()
        };
        if rows.iter().all(|r| cells(self, *r).len() < 2) {
            // One column is a list of lines.
            return self.children(id, ctx);
        }
        // A caption goes above its table.
        for (child, _) in self.inside(id).filter(|(_, t)| *t == Tag::Block) {
            self.node(child, ctx);
        }
        self.end_line(ctx);
        self.item = None;
        // Cells that reach over others leave those empty, within reason: a
        // few tags can ask for millions.
        let mut spare = 4096 + self.html.len() / 8;
        let mut below: Vec<usize> = Vec::new();
        let mut grid: Vec<Vec<String>> = Vec::with_capacity(rows.len());
        for (n, row) in rows.iter().enumerate() {
            let mut line = Vec::new();
            let skip = |line: &mut Vec<String>, below: &mut Vec<usize>| {
                while let Some(left) = below.get_mut(line.len()).filter(|left| **left > 0) {
                    *left -= 1;
                    line.push(String::new());
                }
            };
            for (cell, tag, cols, rows) in cells(self, *row) {
                skip(&mut line, &mut below);
                let mut inner = Ctx { attr: ctx.attr.clone(), ..Ctx::default() };
                self.flat += 1;
                self.cell(cell, tag, n == 0, &mut inner);
                self.flat -= 1;
                let from = line.len();
                line.push(self.take_cell().replace('|', "\\|"));
                let extra = (cols - 1).min(spare);
                spare -= extra;
                line.extend(std::iter::repeat_n(String::new(), extra));
                if rows > 1 && cols * (rows - 1) <= spare {
                    spare -= cols * (rows - 1);
                    below.resize(below.len().max(line.len()), 0);
                    below[from..line.len()].fill(rows - 1);
                }
            }
            skip(&mut line, &mut below);
            if !line.is_empty() {
                grid.push(line);
            }
        }
        let width = grid.iter().map(Vec::len).max().unwrap_or(0);
        let Some(head) = grid.first_mut() else { return };
        head.resize(width, String::new());
        self.formatted = true;
        self.gap = true;
        for (n, row) in grid.iter().enumerate() {
            let mut line = String::from("|");
            for cell in row {
                line.push(' ');
                line.push_str(cell);
                line.push_str(if cell.is_empty() { "|" } else { " |" });
            }
            self.write(&line, false);
            if n == 0 {
                self.write(&format!("|{}", " --- |".repeat(width)), false);
            }
        }
        self.gap = true;
    }

    /// Read a table cell into the current line. The first row looks like a
    /// heading already, so bold says nothing there.
    fn cell(&mut self, id: u32, tag: Tag, head: bool, ctx: &mut Ctx) {
        let look = self.look(id);
        if look.bold == Some(true) && !head && tag == Tag::Cell {
            ctx.attr.marks |= BOLD;
        }
        self.children(id, ctx);
        if head {
            for (_, attr) in &mut self.runs {
                attr.marks &= !BOLD;
            }
        }
    }

    // -- Lines --------------------------------------------------------------

    /// End the line being read, if it has any text.
    fn end_line(&mut self, ctx: &Ctx) {
        if self.flat > 0 {
            self.space();
            self.end_run(&Attr::default());
        } else if self.text.trim().is_empty() {
            // A line with only a non-breaking space is how some apps write
            // an empty one.
            self.blanks += usize::from(self.item.is_none() && self.text.contains('\u{a0}'));
            self.text.clear();
            self.runs.clear();
        } else {
            self.write_line(ctx);
        }
    }

    /// A line break: ends the line, or is an empty one.
    fn line_break(&mut self, ctx: &Ctx) {
        if self.flat == 0 && self.text.trim().is_empty() {
            self.blanks += usize::from(self.item.is_none());
            self.text.clear();
            self.runs.clear();
        } else {
            self.end_line(ctx);
        }
    }

    /// Take the text read so far, trimmed, with its styles.
    fn take(&mut self, keep_indent: bool) -> Content {
        let text = std::mem::take(&mut self.text);
        let runs = std::mem::take(&mut self.runs);
        if text.len() > MAX_LINE {
            self.failed = true;
            return Content::default();
        }
        let end = text.trim_end().len();
        let start = if keep_indent { 0 } else { end - text[..end].trim_start().len() };
        let mut c = Content { text: String::with_capacity(end - start), attr: Vec::with_capacity(end - start) };
        let mut run = runs.iter().peekable();
        for (i, ch) in text[..end].char_indices() {
            while run.next_if(|(to, _)| *to <= i).is_some() {}
            if i >= start {
                c.text.push(if ch == '\u{a0}' { ' ' } else { ch });
                c.attr.push(run.peek().map(|(_, a)| a.clone()).unwrap_or_default());
            }
        }
        c = c.normalized();
        tidy(&mut c, &mut self.links);
        let bare = |a: &Attr| a.link.as_deref().is_none_or(|l| *l == Link::Bare);
        self.formatted |= c.attr.iter().any(|a| a.marks != 0 || !bare(a));
        c
    }

    fn take_cell(&mut self) -> String {
        let want = self.take(false);
        self.written(&want, rich::new_cell).unwrap_or_else(|| rich::escape_text(&want.text))
    }

    /// `want` as `write` manages to write it. Styles that can't be written
    /// next to each other give way to its links, then to its text.
    fn written(&mut self, want: &Content, write: impl Fn(&Content) -> Option<String>) -> Option<String> {
        write(want).or_else(|| {
            let mut loose = want.clone();
            loose.attr.iter_mut().for_each(|a| a.marks = 0);
            write(&loose).or_else(|| {
                loose.attr.fill(Attr::default());
                tidy(&mut loose, &mut self.links);
                write(&loose)
            })
        })
    }

    fn write_line(&mut self, ctx: &Ctx) {
        let item = self.item.take();
        let plain = item.is_none() && ctx.heading == 0;
        let mut want = self.take(ctx.pre && plain);
        let mut style = LineStyle { heading: ctx.heading, ..LineStyle::default() };
        let mut number = 1;
        // Before the text: spaces that put it under its list item, or a
        // marker that isn't the line's own.
        let mut lead = String::new();
        if let Some((mut s, n)) = item {
            self.formatted = true;
            number = n;
            if s.list == Some(List::Bullet) && want.len() > 4 {
                // Notion and others write a checkbox out.
                let checked = want.text.starts_with("[x] ");
                if checked || want.text.starts_with("[ ] ") {
                    want.splice(0..4, "", &Attr::default());
                    s.list = Some(List::Task);
                    s.checked = checked;
                }
            }
            if ctx.quote {
                lead = rich::line_prefix(s, n);
            } else {
                style = LineStyle { heading: ctx.heading, ..s };
            }
        } else if plain && ctx.levels > 0 {
            lead = " ".repeat(ctx.indent);
        }
        if ctx.quote {
            style.list = Some(List::Quote);
        }
        self.formatted |= ctx.heading > 0;
        if !lead.is_empty() {
            want.splice(0..0, &lead, &Attr::default());
        }
        let line = self
            .written(&want, |want| rich::new_line(style, number, want))
            .unwrap_or_else(|| rich::line_prefix(style, number) + &rich::insert::plain_line(&want.text));
        self.write(&line, ctx.quote);
    }

    /// Add a finished line, after the space due before it.
    fn write(&mut self, line: &str, quote: bool) {
        let blanks = self.blanks.max(usize::from(self.gap));
        if !self.out.is_empty() {
            self.out.push('\n');
            for _ in 0..blanks {
                // An empty line inside a quote is part of it.
                self.out.push_str(if quote && self.quoted { "> \n" } else { "\n" });
            }
        }
        self.gap = false;
        self.blanks = 0;
        self.quoted = quote;
        self.out.push_str(line);
        self.failed |= self.out.len() > self.limit;
    }
}

/// The number a list item is written with (`2.`, `1.2.`, `iv.`, `b)`), when
/// the one above it at its level has number `before`; `None` for a bullet.
fn item_number(marker: &str, before: usize) -> Option<usize> {
    let name = marker.trim_start_matches('(').trim_end_matches(['.', ')']);
    let last = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    if last.is_empty() {
        return None;
    }
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return last.parse().ok().filter(|n| *n < 1_000_000_000);
    }
    if !marker.ends_with(['.', ')']) {
        return None;
    }
    let next = before.saturating_add(1);
    // a to z, then aa to zz.
    let first = last.as_bytes()[0];
    let letters = (first.is_ascii_lowercase() && last.bytes().all(|b| b == first)).then(|| (last.len() - 1) * 26 + usize::from(first - b'a') + 1);
    Some(match (roman(&last), letters) {
        (Some(r), Some(l)) if r == next || l != next && matches!(first, b'i' | b'v' | b'x') => r,
        (_, Some(l)) => l,
        (Some(r), None) => r,
        (None, None) => next,
    })
}

/// The value of a Roman number in small letters.
fn roman(s: &str) -> Option<usize> {
    let values: Option<Vec<usize>> = s
        .bytes()
        .map(|b| Some(match b {
            b'i' => 1,
            b'v' => 5,
            b'x' => 10,
            b'l' => 50,
            b'c' => 100,
            b'd' => 500,
            b'm' => 1000,
            _ => return None,
        }))
        .collect();
    let values = values.filter(|v| v.len() <= 15)?;
    // One before a larger one is taken from it: iv, xc.
    let (mut sum, mut largest) = (0usize, 0);
    for &v in values.iter().rev() {
        if v < largest { sum = sum.saturating_sub(v) } else { sum += v }
        largest = largest.max(v);
    }
    Some(sum)
}

fn digits(n: usize) -> usize {
    n.checked_ilog10().unwrap_or(0) as usize + 1
}

/// Styles as Markdown can hold them: links without the spaces around their
/// text, addresses written as plain text as links, and no code that starts
/// or ends with a backtick.
fn tidy(c: &mut Content, links: &mut u32) {
    if c.styled() {
        let chars: Vec<char> = c.text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let first = c.attr[i].clone();
            let code = first.link.is_none() && first.marks & CODE != 0;
            let same = |a: &Attr| if code { a.link.is_none() && a.marks & CODE != 0 } else { a.same_link(&first) };
            let end = (i + 1..chars.len()).find(|&j| !same(&c.attr[j])).unwrap_or(chars.len());
            if code {
                let run = &chars[i..end];
                if run.first() == Some(&'`') || run.last() == Some(&'`') || run.iter().all(|c| c.is_whitespace()) {
                    c.attr[i..end].iter_mut().for_each(|a| a.marks &= !CODE);
                }
            } else if first.link.is_some() {
                let run = i..end;
                let edge = |j: &usize| chars[*j].is_whitespace();
                let spaces: Vec<usize> = run.clone().take_while(edge).chain(run.clone().rev().take_while(edge)).collect();
                for j in spaces {
                    c.attr[j].link = None;
                }
                let label: String = chars[run.clone()].iter().collect();
                let ends = chars.get(end).is_none_or(|c| c.is_whitespace());
                let itself = matches!(first.link.as_deref(), Some(Link::Url(url)) if *url == destination(&label) && !label.contains('\\'));
                if itself && first.marks == 0 && ends && bare_url(&label) == Some(&label) {
                    let bare = Rc::new(Link::Bare);
                    c.attr[run].iter_mut().for_each(|a| a.link = Some(bare.clone()));
                }
            }
            i = end;
        }
    }
    // Bytes and characters looked at.
    let (mut from, mut passed) = (0, 0);
    while let Some(at) = c.text[from..].find("http").map(|n| from + n) {
        passed += c.text[from..at].chars().count();
        let Some(url) = bare_url(&c.text[at..]) else {
            (from, passed) = (at + 4, passed + 4);
            continue;
        };
        let run = passed..passed + url.chars().count();
        (from, passed) = (at + url.len(), run.end);
        let first = &c.attr[run.start];
        let same = c.attr[run.clone()].iter().all(|a| a == first);
        if same && (first.link.is_some() || first.marks & CODE != 0) {
            continue;
        }
        // What follows, or styles, would read as part of the address.
        let marks = if same { first.marks } else { 0 };
        let after = c.text[from..].trim_start_matches([')', '.', ',', ';', ':', '!', '?']);
        let ends = after.is_empty() || after.starts_with(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '>'));
        let bare = marks == 0 && ends && !url.contains('\\');
        let link = if bare { Link::Bare } else { Link::Url(destination(url)) };
        *links += 1;
        let attr = Attr { marks, link: Some(Rc::new(link)), link_at: *links, math: None };
        c.attr[run].fill(attr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Markdown for `html`, whose plain text says nothing more.
    fn md(html: &str) -> String {
        markdown(html, "", false).unwrap_or_else(|| "(plain)".into())
    }

    fn cell(html: &str) -> String {
        markdown(html, "", true).unwrap_or_else(|| "(plain)".into())
    }

    #[test]
    fn styles_links_and_headings() {
        assert_eq!(
            md("<meta charset='utf-8'><h1>Trip <b>plan</b></h1><p>Bring <strong>warm</strong> and <em>dry</em> \
                clothes,\n   see <a href=\"https://example.com/a_(b)\">the list </a>or <s>ask</s> <mark>me</mark>.</p>"),
            "# Trip plan\n\nBring **warm** and *dry* clothes, see [the list](https://example.com/a_%28b%29) or ~~ask~~ ==me==."
        );
        assert_eq!(md("<h2>One<br>two</h2>text"), "## One two\n\ntext");
        assert_eq!(md("<p>a<b>b</b>c <code>x*y</code></p>"), "a**b**c `x*y`");
        assert_eq!(md("<b><i>both</i></b> <kbd>Esc</kbd>"), "***both*** `Esc`");
        assert_eq!(md("<b>10<sup>3</sup></b> H<sub>2</sub>O 4<sup>th</sup>"), "**10³** H₂O 4th");
        assert_eq!(md("<i><q>so</q></i>"), "*“so”*");
    }

    #[test]
    fn text_that_looks_like_markdown_stays_text() {
        assert_eq!(md("<p># not a heading</p><p>- <b>not</b> *a* list</p><p>1. no</p>"), "\\# not a heading\n\n\\- **not** \\*a\\* list\n\n1\\. no");
        assert_eq!(md("<b>x</b><p>| a | b |</p><p>---</p><p>```</p>"), "**x**\n\n\\| a | b |\n\n\\---\n\n\\`\\`\\`");
        assert_eq!(md("<b>x</b> [[Secret]] ![a](b)"), "**x** \\[\\[Secret\\]\\] !\\[a\\](b)");
        // Code that a code span can't hold is text.
        assert_eq!(md("<p><b>b</b> <code>`tick`</code></p>"), "**b** \\`tick\\`");
    }

    #[test]
    fn nothing_active_or_remote_comes_along() {
        assert_eq!(
            md("<b>a</b><script>alert('</p>')</script><style>b{}</style><iframe src='https://x.y'>z</iframe>\
                <img src=x onerror=alert(1)><svg><text>s</text></svg><object data=x>o</object><!-- <b>c</b> --> d"),
            "**a** d"
        );
        for href in ["javascript:alert(1)", " java\nscript:x", "file:///etc/passwd", "data:text/html,x", "/local", "#top", "vbscript:x", "https://"] {
            assert_eq!(md(&format!("<b>x</b> <a href=\"{href}\">go</a>")), "**x** go", "{href}");
        }
        assert_eq!(md("<a href='HTTPS://Example.com/a b)`<\\'>go</a>"), "[go](https://Example.com/a%20b%29%60%3C%5C)");
        assert_eq!(md("<a href='mailto:a@b.c'>write</a>"), "[write](mailto:a@b.c)");
        // Pictures are never embedded, so none loads by itself.
        assert_eq!(md("<img alt='A \n cat' src='https://x.y/c.png'>"), "[A cat](https://x.y/c.png)");
        assert_eq!(md("<b>x</b> <img alt='A cat' src='file:///home/me/c.png'><img src='https://x.y/pixel.gif'>"), "**x**");
        assert_eq!(md("<b>Hi</b> <img alt='😀' src='https://x.y/smile.png'>"), "**Hi** 😀");
        // Hidden text, and characters that hide or reorder text.
        assert_eq!(
            md("<b>a</b><span style='display: none'>1</span><p hidden>2</p><i class='sr-only'>3</i><i style='VISIBILITY:hidden'>4</i>"),
            "**a**"
        );
        assert_eq!(md("<b>a&#x202e;b&#8203;c&#0;d</b>"), "**abcd**");
    }

    #[test]
    fn only_formatting_counts() {
        for plain in [
            "<meta charset='utf-8'><span style=\"color: rgb(0, 0, 0); font-weight: 400; background-color: rgb(255, 255, 0); \
             -webkit-text-stroke-width: 0px; white-space: normal;\">just *text*</span>",
            "<p>one</p><p>two</p>",
            "<div>- a</div><div>- b</div>",
            "<a href='https://example.com/'>https://example.com/</a>",
            "",
            "<script>x</script>",
            // Code editors: the text is the code, or Markdown.
            "<meta charset='utf-8'><div style=\"color: #ccc;font-family: Menlo, Monaco, 'Courier New', monospace;font-weight: normal;\
             white-space: pre;\"><div><span style=\"color: #569cd6;font-weight: bold;\"># Title</span></div></div>",
            "<html><head><meta http-equiv=\"content-type\" content=\"text/html; charset=UTF-8\"></head><body><pre style=\"font-family:'JetBrains Mono',monospace\">\
             <span style=\"font-weight:bold;\">fn</span> main()<br></pre></body></html>",
            "<pre style=\"word-wrap: break-word; white-space: pre-wrap;\"># Read me\n\n- **a**</pre>",
        ] {
            assert_eq!(md(plain), "(plain)", "{plain}");
        }
        // Most of the text would be lost.
        assert_eq!(markdown("<b>a</b><select><option>all the rest</select>", "a all the rest", false), None);
        assert_eq!(markdown("<b>a</b> rest", "a rest", false).as_deref(), Some("**a** rest"));
    }

    #[test]
    fn lists_nest_and_number() {
        assert_eq!(
            md("<p>Buy:</p><ul><li>milk</li><li><p>eggs</p><ol start=\"9\"><li>small</li><li>large<ul><li>brown</li></ul></li></ol></li></ul><p>Done</p>"),
            "Buy:\n\n- milk\n- eggs\n  9. small\n  10. large\n      - brown\n\nDone"
        );
        // Without the closing tags HTML lets people leave out.
        assert_eq!(md("<ul><li>a<li>b<ul><li>c</ul><li>d</ul>"), "- a\n- b\n  - c\n- d");
        assert_eq!(md("<li>alone</li>"), "- alone");
        assert_eq!(md("<ol><li value=4>four<li>five<li><b>1.</b> six</ol>"), "4. four\n5. five\n6. **1.** six");
        assert_eq!(md("<ul><li>a<br>under a<p>and more</p></li><li></li><li><ul><li>b</li></ul></li></ul>"), "- a\n  under a\n  and more\n- b");
        // Checklists: GitHub's, Google Docs', and one spelled out.
        assert_eq!(
            md("<ul><li class='task-list-item'><input type='checkbox' checked disabled> done</li><li><p><input type=checkbox> <b>open</b></p></li>\
                <li role='checkbox' aria-checked='true'><img src='data:image/png;base64,AA' alt='checked'><p>docs</p></li><li>[x] typed</li><li>[ ] too</li></ul>"),
            "- [x] done\n- [ ] **open**\n- [x] docs\n- [x] typed\n- [ ] too"
        );
        assert_eq!(md("<dl><dt>Term<dd>Meaning</dl><hr>End"), "Term\nMeaning\n\n---\n\nEnd");
    }

    #[test]
    fn quotes_and_code() {
        assert_eq!(
            md("<p>He said</p><blockquote><p>One <i>two</i></p><p>three</p><ul><li>four</li></ul></blockquote><p>So.</p>"),
            "He said\n\n> One *two*\n> \n> three\n> \n> - four\n\nSo."
        );
        assert_eq!(
            md("<blockquote style='margin: 0 0 0 40px; border: none; padding: 0px;'>only <b>indented</b></blockquote>"),
            "only **indented**"
        );
        assert_eq!(
            md("<p>Run</p><div class='highlight highlight-source-rust'><pre>fn <b>a</b>() {\n    b&lt;u8&gt;();\n}\n</pre><button>Copy</button></div>"),
            "Run\n\n```rust\nfn a() {\n    b<u8>();\n}\n```"
        );
        assert_eq!(
            md("<pre><code class=\"language-md\">```\n<span>a</span>\n```</code></pre>"),
            "````md\n```\na\n```\n````"
        );
        assert_eq!(md("<pre><code class='language-x`y'><div>a</div><div>b</div></code></pre>"), "```\na\nb\n```");
        // A piece of one line isn't a block.
        assert_eq!(md("<pre><code>cargo run</code></pre>"), "`cargo run`");
        assert_eq!(md("<pre><code>t = \"Q&amp;amp;A\"</code></pre>"), "`t = \"Q&amp;A\"`", "read once");
    }

    #[test]
    fn tables() {
        assert_eq!(
            md("<table><thead><tr><th>Name<th>Size</thead><tbody><tr><td>a|b<td><p>1</p><p><b>big</b></p></tr><tr><td colspan=2>all</tr></table>after"),
            "| Name | Size |\n| --- | --- |\n| a\\|b | 1 **big** |\n| all | |\n\nafter"
        );
        assert_eq!(
            md("<table><tr><td rowspan=2>A</td><td>1</td></tr><tr><td>2</td></tr><tr><td></td><td>3</td><td>4</td></tr></table>"),
            "| A | 1 | |\n| --- | --- | --- |\n| | 2 |\n| | 3 | 4 |"
        );
        // Part of a spreadsheet, as Excel copies it on Windows.
        assert_eq!(md("<col width=64><tr height=20>\n <td>x</td>\n <td>y</td></tr><tr><td>1</td><td>2</td></tr>"), "| x | y |\n| --- | --- |\n| 1 | 2 |");
        // Tables that aren't data.
        assert_eq!(md("<table><tr><td><b>one</b></td></tr><tr><td>two</td></tr></table>"), "**one**\ntwo");
        assert_eq!(
            md("<table><tr><td>menu</td><td><table><tr><td>a<td>b</table></td></tr></table>"),
            "menu\n\n| a | b |\n| --- | --- |"
        );
        // A table of nothing but cells reads back as one.
        let doc = rich::Doc::parse("| Name | Size |\n| --- | --- |\n| | 2 |\n");
        assert!(doc.table(0).is_some_and(|t| t.rows.len() == 2 && t.rows[1].cells.len() == 2));
    }

    #[test]
    fn a_table_cell_gets_one_line() {
        assert_eq!(cell("<h1>Big</h1><p>a <b>b|c</b></p><ul><li>d</li><li>e</li></ul>"), "Big a **b|c** d e");
        assert_eq!(cell("<p>only text</p>"), "(plain)");
    }

    #[test]
    fn google_docs() {
        // Every paragraph has no margin, and an empty one is a line break.
        let html = "<meta charset='utf-8'><b style=\"font-weight:normal;\" id=\"docs-internal-guid-0\"><h1 dir=\"ltr\" style=\"line-height:1.38;margin-top:20pt;margin-bottom:6pt;\">\
            <span style=\"font-size:20pt;font-family:Arial,sans-serif;font-weight:400;white-space:pre-wrap;\">Plan</span></h1>\
            <p dir=\"ltr\" style=\"line-height:1.38;margin-top:0pt;margin-bottom:0pt;\"><span style=\"font-weight:400;font-style:normal;white-space:pre-wrap;\">First </span>\
            <span style=\"font-weight:700;text-decoration:none;white-space:pre-wrap;\">bold</span><span style=\"font-weight:400;background-color:#ffff00;white-space:pre-wrap;\"> lit</span></p>\
            <p dir=\"ltr\" style=\"line-height:1.38;margin-top:0pt;margin-bottom:0pt;\"><span style=\"font-weight:400;font-style:italic;\">Second</span></p><br />\
            <ul style=\"margin-top:0;margin-bottom:0;\"><li dir=\"ltr\" aria-level=\"1\"><p dir=\"ltr\" role=\"presentation\" style=\"margin-top:0pt;margin-bottom:0pt;\"><span>a</span></p></li>\
            <ul style=\"margin-top:0;\"><li aria-level=\"2\"><p><span>b</span></p></li></ul></ul></b><br class=\"Apple-interchange-newline\">";
        assert_eq!(md(html), "# Plan\nFirst **bold** ==lit==\n*Second*\n\n- a\n  - b");
    }

    #[test]
    fn word() {
        let item = |level: usize, marker: &str, text: &str| {
            format!(
                "<p class=MsoListParagraphCxSpMiddle style='margin-left:.5in;text-indent:-.25in;mso-list:l0 level{level} lfo1'><![if !supportLists]>\
                 <span style='font-family:Symbol'><span style='mso-list:Ignore'>{marker}<span style='font:7.0pt \"Times New Roman\"'>&nbsp;&nbsp; </span></span></span>\
                 <![endif]>{text}<o:p></o:p></p>\r\n\r\n"
            )
        };
        let html = format!(
            "<html xmlns:o=\"urn:schemas-microsoft-com:office:office\"><head><style><!-- p.MsoNormal {{margin:0in}} --></style></head><body lang=EN-US>\
             <!--StartFragment--><p class=MsoTitle>Report<o:p></o:p></p>\r\n<p class=MsoNormal>It&#8217;s <b>due</b>\r\nsoon<span style='mso-spacerun:yes'>  </span>\
             <span style='background:yellow;mso-highlight:yellow'>now</span><o:p></o:p></p><p class=MsoNormal><o:p>&nbsp;</o:p></p>{}{}{}{}<p class=MsoNormal>End</p><!--EndFragment--></body></html>",
            item(1, "1.", "one"),
            item(2, "·", "dot"),
            item(2, "b)", "bee"),
            item(1, "2.", "two")
        );
        assert_eq!(md(&html), "# Report\n\nIt’s **due** soon ==now==\n\n1. one\n   - dot\n   2. bee\n2. two\n\nEnd");
        // Bold titles have bold numbers.
        let bold = "<p style='mso-list:l0 level1 lfo1'><b><span><span style='mso-list:Ignore'>1.<span>&nbsp;</span></span></span></b><b>Scope</b></p>";
        assert_eq!(md(bold), "1. **Scope**");
        let outline = [(1, "1."), (2, "1.1."), (2, "1.2."), (3, "i."), (3, "ii."), (3, "iii."), (1, "2."), (2, "a.")];
        let html: String = outline.map(|(level, marker)| item(level, marker, "x")).concat();
        assert_eq!(md(&html), "1. x\n   1. x\n   2. x\n      1. x\n      2. x\n      3. x\n2. x\n   1. x");
    }

    #[test]
    fn list_numbers_are_read_as_written() {
        let count = |markers: &str| {
            let mut before = 0;
            markers.split(' ').map(|m| { before = item_number(m, before).unwrap_or(0); before }).collect::<Vec<_>>()
        };
        assert_eq!(count("i. ii. iii. iv. v. vi. vii. viii. ix. x. xi."), (1..=11).collect::<Vec<_>>());
        let letters: Vec<String> = (b'A'..=b'Z').map(|b| format!("({})", char::from(b))).collect();
        assert_eq!(count(&letters.join(" ")), (1..=26).collect::<Vec<_>>());
        assert_eq!(count("z) aa) bb)"), [26, 27, 28]);
        assert_eq!(count("XL. xc) MMXXVI."), [40, 90, 2026]);
        assert_eq!(count("v."), [5]);
        assert_eq!(count("3 1.2.7 가. é)"), [3, 7, 8, 9]);
        assert_eq!(count("· o § . -"), [0; 5]);
        assert_eq!(count("99999999999."), [0]);
        assert_eq!(count(&format!("{}.", "m".repeat(400))), [399 * 26 + 13]);
    }

    #[test]
    fn drawings_without_closing_tags_end_there() {
        assert_eq!(md("<p><b>Total</b> cost <svg width=\"9\"/> is 40 euros</p><p>More</p>"), "**Total** cost is 40 euros\n\nMore");
        let paths = "<path d='M0 0'/>".repeat(300);
        assert_eq!(md(&format!("<b>a</b> <svg><g>{paths}</g></svg> b<svg>{paths}</svg><p>c</p>")), "**a** b\n\nc");
        assert_eq!(md("<b/>x"), "**x**", "HTML gives the slash no meaning");
    }

    #[test]
    fn spaces_at_the_ends_keep_words_apart() {
        let to = |html: &str, plain: &str, cell: bool| markdown(html, plain, cell).unwrap_or_default();
        assert_eq!(to("<span> and </span><b>more</b>", " and more", false), " and **more**");
        assert_eq!(to("<b>word </b>", "word ", false), "**word** ");
        assert_eq!(to("<b>word </b>", "\u{a0}word ", true), " **word** ");
        assert_eq!(to("<h2>a </h2><p>b <i>c</i> </p>", " a \n\nb c ", false), "## a\n\nb *c* ");
        assert_eq!(to("<ul><li>a </li></ul>", "a ", false), "- a");
    }

    #[test]
    fn addresses_stay_links() {
        assert_eq!(md("<b>See</b> https://example.com/a_b."), "**See** https://example.com/a_b.");
        assert_eq!(md("<b>See https://example.com/a_b</b>"), "**See [https://example.com/a_b](https://example.com/a_b)**");
        assert_eq!(md("<i>x</i> <a href='https://example.com/a_b'>https://example.com/a_b</a> y"), "*x* https://example.com/a_b y");
        assert_eq!(md("<a href='https://a.b/1'>one</a><a href='https://a.b/2'> two</a>"), "[one](https://a.b/1) [two](https://a.b/2)");
    }

    #[test]
    fn entities() {
        assert_eq!(WINDOWS.chars().count(), 32);
        assert_eq!(LATIN.split_ascii_whitespace().count(), 96);
        assert_eq!(decoded("&amp;lt; &eacute;&yuml;&nbsp;&#147;&#x41;&hellip; &nope; & &#xffffff; AT&T;"), "&lt; éÿ\u{a0}“A… &nope; & &#xffffff; AT&T;");
    }

    /// Whatever the HTML, it is read in one go and never crashes.
    #[test]
    fn broken_and_hostile_html() {
        for html in [
            "<", "<b", "<b x", "<b x=", "<b x='", "</", "</b", "<!--", "<!", "<a href=\"x", "<script>", "<script></scrip", "<table>", "<td>", "<tr><td>a",
            "</p></b><b>a", "<b>&", "<b>&#", "<ol start=99999999999999999999><li>a", "<li value=-1>a", "<b =x == '>a", "<td colspan=0 rowspan=9999999>a<td>b",
            "<b>é<i>日本</b>語</i>", "<img alt>", "<pre>", "<pre></pre>", "<ul><li><pre>a\nb</pre></ul>", "<h1></h1><h9>a", "<b>\u{a0}</b>",
        ] {
            let _ = md(html);
            let _ = cell(html);
        }
        // Each of these grows with the square of its size when done badly.
        let n = 200_000;
        let start = std::time::Instant::now();
        for (open, end) in [
            ("<b>", ""), ("<div>", ""), ("<ul><li>", ""), ("<p>x", ""), ("<td>x", ""), ("<table><tr><td>", ""), ("<", ""), ("&", ""), ("<b>x</i>", ""),
            ("<b>[", "</b>"), ("<b>*", "</b>"), ("<b>`", "</b>"), ("http://a ", "<b>x</b>"), ("<a href=https://a.b>x</a>", ""), ("<!-", ""), ("</script", ""),
            ("<td rowspan=1000 colspan=1000>x", "<tr><td>y"), ("<sup>1</sup>", ""), ("<code>`</code>", ""), ("<i class=x>", "a"), ("&nbsp;<br>", "<b>x</b>"),
        ] {
            let html = open.repeat(n) + end;
            let out = markdown(&html, "", false).unwrap_or_default();
            assert!(out.len() <= html.len() * 9 + 8192, "{open}: {} from {}", out.len(), html.len());
        }
        let long = format!("<a href='https://a.b/{}'>{}</a>", "x".repeat(4000), "y<br>".repeat(100_000));
        assert_eq!(markdown(&long, "", false), None);
        assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
    }

    /// Any mix of tags, closed or not: no crash, and what comes out is made
    /// of blocks that each read as one.
    #[test]
    fn any_mix_of_tags() {
        let tags = [
            "b", "i", "a href='https://q.r'", "code", "p", "div", "h2", "ul", "ol start=9", "li", "li role=checkbox", "blockquote", "pre", "table", "tr", "td",
            "td colspan=3", "td rowspan=2", "th", "tbody", "br", "hr", "dl", "dt", "sup", "q", "button", "select", "img alt=x src=https://x.y/z",
            "p style='mso-list:l0 level2'", "span style='mso-list:Ignore'", "span style='white-space:pre'",
        ];
        let mut seed = 11u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as usize % n
        };
        for _ in 0..3000 {
            let mut html = String::new();
            for _ in 0..1 + next(40) {
                let tag = tags[next(tags.len())];
                match next(3) {
                    0 => html.push_str(&format!("<{tag}>")),
                    1 => html.push_str(&format!("</{}>", tag.split(' ').next().unwrap_or_default())),
                    _ => html.push_str(["x", " y ", "\n", "1.", "&nbsp;", "z|", "#", "- "][next(8)]),
                }
            }
            let _ = cell(&html);
            let out = markdown(&html, "", false).unwrap_or_default();
            assert!(!out.contains("!["), "{html:?} gave {out:?}");
            assert_eq!(rich::Doc::parse(&out).src, out);
        }
    }

    /// Whatever comes out reads back as what went in, on as many lines.
    #[test]
    fn every_line_reads_back() {
        let pieces = ["a", " ", "*", "**", "_", "`", "[", "](", ")", "~~", "==", "#", "- ", "1. ", "> ", "|", "\\", "<", "https://x.y", "!", "😀", "é", "[x] "];
        let mut seed = 7u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as usize % n
        };
        for _ in 0..3000 {
            let mut text = String::new();
            let mut html = String::new();
            for _ in 0..1 + next(8) {
                let run: String = (0..1 + next(4)).map(|_| pieces[next(pieces.len())]).collect();
                let escaped = run.replace('&', "&amp;").replace('<', "&lt;");
                let (open, close) = [("", ""), ("<b>", "</b>"), ("<i>", "</i>"), ("<code>", "</code>"), ("<a href='https://q.r'>", "</a>"), ("<b><i>", "</i></b>")][next(6)];
                text.push_str(&run);
                html.push_str(&format!("{open}{escaped}{close}"));
            }
            let shown = text.split(' ').filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            for (block, out) in [
                ("p", markdown(&format!("<p>{html}</p><p><b>end</b></p>"), "", false)),
                ("h2", markdown(&format!("<h2>{html}</h2><p><b>end</b></p>"), "", false)),
                ("blockquote", markdown(&format!("<blockquote>{html}</blockquote><p><b>end</b></p>"), "", false)),
            ] {
                let out = out.unwrap_or_default();
                let doc = rich::Doc::parse(&out);
                let lines = if shown.is_empty() { 1 } else { 3 };
                assert_eq!(doc.blocks.len(), lines, "{block} {html:?} gave {out:?}");
                if !shown.is_empty() {
                    let read = doc.rich(rich::FieldKey::body(0)).content.text;
                    assert_eq!(read, shown, "{block} {html:?} gave {out:?}");
                    assert_eq!(doc.line(0).map(|l| l.style.heading), Some(if block == "h2" { 2 } else { 0 }), "{out:?}");
                }
            }
        }
    }
}

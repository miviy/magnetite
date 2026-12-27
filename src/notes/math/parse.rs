//! Reads LaTeX math into [`Node`]s. It goes through the source once, never
//! expands anything and stops at fixed limits, so no source is slow to read.
use super::symbols::{FUNCTIONS, SYMBOLS};
use super::{Class, Error};

/// Deepest nesting of groups, fractions and the like.
const MAX_DEPTH: u8 = 40;
/// Most parts of one equation.
const MAX_NODES: usize = 6000;

/// The alphabet letters are drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Alphabet {
    /// Italic letters and upright digits.
    Normal,
    Upright,
    Italic,
    Bold,
    BoldItalic,
    Double,
    Script,
    Fraktur,
    Sans,
    Mono,
}

/// How large the parts after a `\displaystyle` and the like are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Size {
    Display,
    Text,
    Script,
    ScriptScript,
}

/// How a column of a [`Table`] is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug)]
pub(super) struct Table {
    pub rows: Vec<Vec<Vec<Node>>>,
    pub columns: Vec<Align>,
    /// Lines down the table, before these columns (or after the last).
    pub bars: Vec<usize>,
    /// Lines across it, above these rows (or below the last).
    pub rules: Vec<usize>,
    /// Lined up at `&`: pairs of columns that touch, in display size.
    pub aligned: bool,
    pub small: bool,
}

#[derive(Debug)]
pub(super) enum Node {
    Symbol(char, Class),
    /// Words, set as they are.
    Text(String),
    Group(Vec<Node>),
    /// Spaced as if it were of another kind.
    As(Class, Vec<Node>),
    /// `limits`: whether the scripts go above and below, if the source says.
    /// `end`: the byte after the base, when a caret can stand there.
    Scripts { base: Option<Box<Node>>, sub: Option<Vec<Node>>, sup: Option<Vec<Node>>, limits: Option<bool>, end: Option<usize> },
    Function(String, bool),
    Fraction { over: Vec<Node>, under: Vec<Node>, line: bool, size: Option<Size>, around: Option<(char, char)> },
    Root { of: Vec<Node>, degree: Option<Vec<Node>> },
    /// Brackets as tall as what is in them; `None` draws nothing.
    Fence { left: Option<char>, body: Vec<Node>, right: Option<char> },
    Middle(Option<char>),
    /// A bracket of a chosen height.
    Big(Option<char>, f32, Class),
    Accent { mark: char, over: Vec<Node>, wide: bool },
    /// A line, brace or arrow as wide as what it is above or below.
    Stretch { mark: Mark, body: Vec<Node>, above: bool },
    Stack { base: Vec<Node>, above: Option<Vec<Node>>, below: Option<Vec<Node>> },
    Arrow { mark: char, above: Vec<Node>, below: Vec<Node> },
    Table(Table),
    Space(f32),
    /// For the rest of its group.
    Size(Size),
    /// For the rest of its group.
    Color([u8; 3]),
    Boxed(Vec<Node>),
    /// The room something takes: (`width`, `height`).
    Phantom(Vec<Node>, bool, bool),
    /// Struck out, with how.
    Struck(Vec<Node>, Strike),
    /// Where a caret can stand: the byte of the source that is there. Only
    /// [`read`] makes these.
    Stop(usize),
}

/// Whether a list has nothing in it.
pub(super) fn blank(nodes: &[Node]) -> bool {
    nodes.iter().all(|n| matches!(n, Node::Stop(_)))
}

/// Whether a caret stands in `node` when it stands before it: a `{}` alone or
/// under scripts shows as one empty box.
fn starts_empty(node: &Node) -> bool {
    match node {
        Node::Group(nodes) => matches!(nodes.as_slice(), [Node::Stop(_)]),
        Node::Scripts { base: Some(base), .. } => starts_empty(base),
        _ => false,
    }
}

/// What a [`Row`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    Plain,
    /// Above or below another part.
    Script,
    /// In square brackets.
    Optional,
    /// Words, not math.
    Words,
    /// A `{}` with nothing in it: what is written there takes its place.
    Hole,
    /// A cell of a [`Grid`].
    Cell { grid: usize, row: usize, column: usize },
}

/// Parts side by side in the source: a place to write in.
#[derive(Clone, Debug)]
pub(super) struct Row {
    pub start: usize,
    /// The end of its last item.
    pub end: usize,
    pub items: Vec<Item>,
    pub slot: Slot,
}

/// One part of a [`Row`], with its scripts.
#[derive(Clone, Copy, Debug)]
pub(super) struct Item {
    pub start: usize,
    pub end: usize,
    pub class: Option<Class>,
    /// The end of what its scripts are on, if a caret can stand there.
    pub base: Option<usize>,
}

/// A table, or lines under each other.
#[derive(Clone, Copy, Debug)]
pub(super) struct Grid {
    /// Any number of columns makes sense.
    pub columns: bool,
}

/// What [`read`] finds besides the nodes.
#[derive(Debug, Default)]
pub(super) struct Places {
    /// Inner ones come before the row they are in.
    pub rows: Vec<Row>,
    pub grids: Vec<Grid>,
    /// Arguments written without braces, as in `x^2`.
    pub bare: Vec<(usize, usize)>,
    /// Where the list just read starts, if an `\over` or the like divides it:
    /// its last row is only what is below.
    divided: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    Line,
    Symbol(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Strike {
    /// `\not`: a slash through the middle of one symbol.
    Not,
    Up,
    Down,
    Cross,
}

/// What is above an `\over` or the like, whether it draws a line, and the
/// brackets around it all.
type Split = (Vec<Node>, bool, Option<(char, char)>);

/// What ended a list of nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Source,
    Brace,
    Right,
    /// `\end`, before its name.
    Env,
    Cell,
    Row,
}

struct Parser<'a> {
    s: &'a str,
    at: usize,
    depth: u8,
    nodes: usize,
    alphabet: Alphabet,
    /// Kept for an equation being edited.
    places: Option<Places>,
    /// Inside what is edited as one piece.
    whole: bool,
}

type Parsed<T> = Result<T, Error>;

pub(super) fn parse(s: &str) -> Parsed<Vec<Node>> {
    all(&mut Parser { s, at: 0, depth: 0, nodes: 0, alphabet: Alphabet::Normal, places: None, whole: false })
}

/// [`parse`] for editing: the nodes have [`Node::Stop`]s in them.
pub(super) fn read(s: &str) -> Parsed<(Vec<Node>, Places)> {
    let mut p = Parser { s, at: 0, depth: 0, nodes: 0, alphabet: Alphabet::Normal, places: Some(Places::default()), whole: false };
    let nodes = all(&mut p)?;
    Ok((nodes, p.places.unwrap_or_default()))
}

fn all(p: &mut Parser) -> Parsed<Vec<Node>> {
    let (first, end) = p.list()?;
    match end {
        End::Source => Ok(first),
        // Lines and `&` outside an environment line up like `aligned`.
        End::Cell | End::Row => {
            let mut table = Table { rows: vec![vec![first]], columns: Vec::new(), bars: Vec::new(), rules: Vec::new(), aligned: true, small: false };
            let grid = p.grid(false);
            p.cell(grid, 0, 0);
            let mut end = end;
            loop {
                match end {
                    End::Row => {
                        p.row_gap()?;
                        table.rows.push(Vec::new());
                    }
                    End::Cell => {}
                    End::Source => break,
                    other => return Err(p.unexpected(other)),
                }
                let (cell, next) = p.list()?;
                let row = table.rows.len() - 1;
                if let Some(cells) = table.rows.last_mut() {
                    p.cell(grid, row, cells.len());
                    cells.push(cell);
                }
                end = next;
            }
            p.finish(grid, &mut table);
            Ok(vec![Node::Table(table)])
        }
        other => Err(p.unexpected(other)),
    }
}

/// The class of a symbol typed as itself.
fn class_of(c: char) -> Option<Class> {
    Some(match c {
        '+' | '-' | '*' | '\u{2212}' | '\u{b7}' => Class::Bin,
        '=' | '<' | '>' | ':' => Class::Rel,
        '(' | '[' => Class::Open,
        ')' | ']' | '!' | '?' => Class::Close,
        ',' | ';' => Class::Punct,
        c if c.is_ascii() => Class::Ord,
        c => return SYMBOLS.iter().find(|(_, s, _)| *s == c).map(|s| s.2),
    })
}

fn color(name: &str) -> Option<[u8; 3]> {
    if let Some(hex) = name.strip_prefix('#') {
        if hex.len() != 6 {
            return None;
        }
        let n = u32::from_str_radix(hex, 16).ok()?;
        return Some([(n >> 16) as u8, (n >> 8) as u8, n as u8]);
    }
    Some(match name {
        "red" => [220, 50, 47],
        "green" => [40, 150, 70],
        "blue" => [50, 110, 220],
        "orange" => [225, 120, 30],
        "yellow" => [200, 160, 0],
        "purple" | "violet" => [140, 80, 200],
        "magenta" | "pink" => [215, 60, 150],
        "cyan" | "teal" => [20, 150, 165],
        "brown" => [150, 95, 50],
        "gray" | "grey" => [128, 128, 128],
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        _ => return None,
    })
}

/// `c` in an alphabet, as the character that draws it.
pub(super) fn styled(c: char, a: Alphabet) -> char {
    use Alphabet::*;
    let at = |first: u32, n: u32| char::from_u32(first + n).unwrap_or(c);
    match c {
        'A'..='Z' => {
            let n = c as u32 - 'A' as u32;
            match (a, c) {
                (Upright, _) => c,
                (Normal | Italic, _) => at(0x1D434, n),
                (Bold, _) => at(0x1D400, n),
                (BoldItalic, _) => at(0x1D468, n),
                (Double, 'C') => 'ℂ',
                (Double, 'H') => 'ℍ',
                (Double, 'N') => 'ℕ',
                (Double, 'P') => 'ℙ',
                (Double, 'Q') => 'ℚ',
                (Double, 'R') => 'ℝ',
                (Double, 'Z') => 'ℤ',
                (Double, _) => at(0x1D538, n),
                (Script, 'B') => 'ℬ',
                (Script, 'E') => 'ℰ',
                (Script, 'F') => 'ℱ',
                (Script, 'H') => 'ℋ',
                (Script, 'I') => 'ℐ',
                (Script, 'L') => 'ℒ',
                (Script, 'M') => 'ℳ',
                (Script, 'R') => 'ℛ',
                (Script, _) => at(0x1D49C, n),
                (Fraktur, 'C') => 'ℭ',
                (Fraktur, 'H') => 'ℌ',
                (Fraktur, 'I') => 'ℑ',
                (Fraktur, 'R') => 'ℜ',
                (Fraktur, 'Z') => 'ℨ',
                (Fraktur, _) => at(0x1D504, n),
                (Sans, _) => at(0x1D5A0, n),
                (Mono, _) => at(0x1D670, n),
            }
        }
        'a'..='z' => {
            let n = c as u32 - 'a' as u32;
            match (a, c) {
                (Upright, _) => c,
                (Normal | Italic, 'h') => 'ℎ',
                (Normal | Italic, _) => at(0x1D44E, n),
                (Bold, _) => at(0x1D41A, n),
                (BoldItalic, _) => at(0x1D482, n),
                (Double, _) => at(0x1D552, n),
                (Script, 'e') => 'ℯ',
                (Script, 'g') => 'ℊ',
                (Script, 'o') => 'ℴ',
                (Script, _) => at(0x1D4B6, n),
                (Fraktur, _) => at(0x1D51E, n),
                (Sans, _) => at(0x1D5BA, n),
                (Mono, _) => at(0x1D68A, n),
            }
        }
        '0'..='9' => {
            let n = c as u32 - '0' as u32;
            match a {
                Bold | BoldItalic => at(0x1D7CE, n),
                Double => at(0x1D7D8, n),
                Sans => at(0x1D7E2, n),
                Mono => at(0x1D7F6, n),
                _ => c,
            }
        }
        '\u{391}'..='\u{3a9}' => {
            let n = c as u32 - 0x391;
            match a {
                Bold => at(0x1D6A8, n),
                Italic => at(0x1D6E2, n),
                BoldItalic => at(0x1D71C, n),
                _ => c,
            }
        }
        '\u{3b1}'..='\u{3c9}' => {
            let n = c as u32 - 0x3b1;
            match a {
                Upright => c,
                Bold => at(0x1D6C2, n),
                BoldItalic => at(0x1D736, n),
                _ => at(0x1D6FC, n),
            }
        }
        'ϵ' | 'ϑ' | 'ϰ' | 'ϕ' | 'ϱ' | 'ϖ' => {
            let n = match c {
                'ϵ' => 0,
                'ϑ' => 1,
                'ϰ' => 2,
                'ϕ' => 3,
                'ϱ' => 4,
                _ => 5,
            };
            match a {
                Upright => c,
                Bold => at(0x1D6DC, n),
                BoldItalic => at(0x1D750, n),
                _ => at(0x1D716, n),
            }
        }
        _ => c,
    }
}

impl<'a> Parser<'a> {
    fn error(&self, message: impl Into<String>) -> Error {
        Error { message: message.into(), at: self.at.min(self.s.len()) }
    }

    fn unexpected(&self, end: End) -> Error {
        self.error(match end {
            End::Source => "Something is missing at the end",
            End::Brace => "There is a } without a {",
            End::Right => "There is a \\right without a \\left",
            End::Env => "There is an \\end without a \\begin",
            End::Cell => "& only works in a table or lined-up equations",
            End::Row => "\\\\ can't start a new line here",
        })
    }

    fn rest(&self) -> &'a str {
        &self.s[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn skip_space(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.at += c.len_utf8();
            } else if c == '%' {
                self.at += self.rest().find('\n').unwrap_or(self.rest().len());
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        if found {
            self.at += c.len_utf8();
        }
        found
    }

    /// The name of the command at the backslash here, going past it.
    fn command(&mut self) -> &'a str {
        let rest = &self.rest()[1..];
        let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        let len = if letters > 0 { letters } else { rest.chars().next().map_or(0, char::len_utf8) };
        self.at += 1 + len;
        &rest[..len]
    }

    /// The command here, without going past it.
    fn peek_command(&self) -> Option<&'a str> {
        let rest = self.rest().strip_prefix('\\')?;
        let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        Some(&rest[..if letters > 0 { letters } else { rest.chars().next().map_or(0, char::len_utf8) }])
    }

    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Parsed<T>) -> Parsed<T> {
        if self.depth == MAX_DEPTH {
            return Err(self.error("Too many parts inside each other"));
        }
        self.depth += 1;
        let out = read(self);
        self.depth -= 1;
        out
    }

    /// The places a caret can go, where they are wanted.
    fn places(&mut self) -> Option<&mut Places> {
        self.places.as_mut().filter(|_| !self.whole)
    }

    /// Say what the row just read is.
    fn slot(&mut self, slot: Slot) {
        if let Some(row) = self.places().and_then(|p| p.rows.last_mut()) {
            row.slot = slot;
        }
    }

    /// A new table. Its cells are named after it.
    fn grid(&mut self, columns: bool) -> usize {
        self.places().map_or(0, |p| {
            p.grids.push(Grid { columns });
            p.grids.len() - 1
        })
    }

    /// Say that the list just read is a cell.
    fn cell(&mut self, grid: usize, row: usize, column: usize) {
        let slot = Slot::Cell { grid, row, column };
        let Some(places) = self.places() else { return };
        match (places.divided, places.rows.last_mut()) {
            (Some(start), Some(below)) => {
                let end = below.end;
                places.rows.push(Row { start, end, items: vec![Item { start, end, class: None, base: None }], slot });
            }
            (None, Some(last)) => last.slot = slot,
            _ => {}
        }
    }

    /// Read what is edited as one piece.
    fn as_one<T>(&mut self, read: impl FnOnce(&mut Self) -> T) -> T {
        let was = std::mem::replace(&mut self.whole, true);
        let out = read(self);
        self.whole = was;
        out
    }

    /// `row` has ended, with these nodes.
    fn end_row(&mut self, mut row: Row, out: &mut Vec<Node>) {
        let Some(places) = self.places() else { return };
        row.end = row.items.last().map_or(row.start, |i| i.end);
        // An empty box alone is the row's own.
        if !(row.items.len() == 1 && matches!(out.as_slice(), [node @ Node::Group(_)] if starts_empty(node))) {
            out.push(Node::Stop(row.end));
        }
        places.rows.push(row);
    }

    /// Nodes up to what ends them, which it goes past.
    fn list(&mut self) -> Parsed<(Vec<Node>, End)> {
        let alphabet = self.alphabet;
        let out = self.deeper(Self::list_here);
        self.alphabet = alphabet;
        out
    }

    fn list_here(&mut self) -> Parsed<(Vec<Node>, End)> {
        let mut out: Vec<Node> = Vec::new();
        // What `\over` and the like divide.
        let mut split: Option<Split> = None;
        let on = self.places().is_some();
        let new = |at: usize| Row { start: at, end: at, items: Vec::new(), slot: Slot::Plain };
        let first = self.at;
        let mut row = new(first);
        // What shows nothing itself, such as a colour, goes with the next item.
        let mut from: Option<usize> = None;
        let mut read = self.at;
        let end = loop {
            self.skip_space();
            let Some(c) = self.peek() else { break End::Source };
            match c {
                '}' => {
                    self.at += 1;
                    break End::Brace;
                }
                '&' => {
                    self.at += 1;
                    break End::Cell;
                }
                '\\' => match self.peek_command().unwrap_or_default() {
                    "\\" | "cr" | "newline" => {
                        self.command();
                        break End::Row;
                    }
                    "right" => {
                        self.command();
                        break End::Right;
                    }
                    "end" => {
                        self.command();
                        break End::Env;
                    }
                    over @ ("over" | "choose" | "atop") => {
                        if split.is_some() {
                            return Err(self.error("Only one \\over fits in a group"));
                        }
                        self.end_row(std::mem::replace(&mut row, new(0)), &mut out);
                        self.command();
                        (row.start, from) = (self.at, None);
                        split = Some((std::mem::take(&mut out), over == "over", (over == "choose").then_some(('(', ')'))));
                        continue;
                    }
                    _ => {}
                },
                _ => {}
            }
            let start = *from.get_or_insert(self.at);
            let node = self.scripted()?;
            read = self.at;
            if let Some(node) = node {
                if on && !matches!(node, Node::Size(_) | Node::Color(_)) {
                    let base = match &node {
                        Node::Scripts { end, .. } => *end,
                        _ => None,
                    };
                    row.items.push(Item { start, end: read, class: super::layout::class(&node), base });
                    if !starts_empty(&node) {
                        out.push(Node::Stop(start));
                    }
                    from = None;
                }
                out.push(node);
            }
        };
        if let Some(start) = from.filter(|&start| on && start < read) {
            row.items.push(Item { start, end: read, class: None, base: None });
            out.push(Node::Stop(start));
        }
        self.end_row(row, &mut out);
        if let Some(places) = self.places() {
            places.divided = split.is_some().then_some(first);
        }
        if let Some((over, line, around)) = split {
            out = vec![Node::Fraction { over, under: out, line, size: None, around }];
        }
        Ok((out, end))
    }

    /// One symbol or construct with its scripts.
    fn scripted(&mut self) -> Parsed<Option<Node>> {
        let start = self.at;
        let mut base = if matches!(self.peek(), Some('^' | '_' | '\'')) { None } else { self.atom()? };
        let end = self.at;
        if base.is_none() && !matches!(self.peek(), Some('^' | '_' | '\'')) {
            return Ok(None);
        }
        let (mut sub, mut sup, mut limits) = (None, None, None);
        let mut primes = Vec::new();
        // Where it ends: space after it is not its own.
        let mut last = self.at;
        loop {
            last = last.max(self.at);
            self.skip_space();
            match self.peek() {
                Some('\'') => {
                    self.at += 1;
                    primes.push(Node::Symbol('′', Class::Ord));
                    self.count()?;
                }
                Some('^') => {
                    if sup.is_some() {
                        return Err(self.error("Two superscripts in a row: put one in braces"));
                    }
                    self.at += 1;
                    sup = Some(self.argument("^")?);
                }
                Some('_') => {
                    if sub.is_some() {
                        return Err(self.error("Two subscripts in a row: put one in braces"));
                    }
                    self.at += 1;
                    sub = Some(self.argument("_")?);
                }
                Some('\\') if matches!(self.peek_command(), Some("limits" | "nolimits")) => {
                    limits = Some(self.command() == "limits");
                }
                _ => break,
            }
        }
        self.at = last;
        if !primes.is_empty() {
            primes.extend(sup.take().unwrap_or_default());
            sup = Some(primes);
        }
        if sub.is_none() && sup.is_none() {
            return Ok(base);
        }
        let mut after = None;
        if self.places().is_some() {
            match &base {
                Some(node) => after = (!starts_empty(node)).then_some(end),
                // Something can be written before the scripts.
                None => base = Some(Node::Group(vec![Node::Stop(start)])),
            }
        }
        Ok(Some(Node::Scripts { base: base.map(Box::new), sub, sup, limits, end: after }))
    }

    fn count(&mut self) -> Parsed<()> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err(self.error("This equation is too long"));
        }
        Ok(())
    }

    /// `{…}` or the one symbol that a command takes.
    fn argument(&mut self, of: &str) -> Parsed<Vec<Node>> {
        self.skip_space();
        let missing = |p: &Self| p.error(if of == "^" || of == "_" { format!("Something is missing after {of}") } else { format!("\\{of} needs something in braces") });
        match self.peek() {
            None | Some('}' | '&' | '^' | '_') => Err(missing(self)),
            Some('{') => {
                self.at += 1;
                let nodes = self.braced()?;
                if of == "^" || of == "_" {
                    self.slot(Slot::Script);
                }
                Ok(nodes)
            }
            Some('\\') if matches!(self.peek_command(), Some("\\" | "right" | "end" | "over")) => Err(missing(self)),
            Some(_) => {
                let start = self.at;
                let node = self.deeper(Self::atom)?.ok_or_else(|| missing(self))?;
                let end = self.at;
                if let Some(places) = self.places() {
                    places.bare.push((start, end));
                }
                Ok(vec![node])
            }
        }
    }

    /// The rest of a group whose brace was read.
    fn braced(&mut self) -> Parsed<Vec<Node>> {
        match self.list()? {
            (nodes, End::Brace) => Ok(nodes),
            (_, End::Source) => Err(self.error("A } is missing")),
            (_, other) => Err(self.unexpected(other)),
        }
    }

    /// `[…]`, if there is one.
    fn optional(&mut self) -> Parsed<Option<Vec<Node>>> {
        self.skip_space();
        if self.peek() != Some('[') {
            return Ok(None);
        }
        // Up to its own bracket: read apart from what follows.
        let start = self.at + 1;
        let mut depth = 0usize;
        let mut bytes = self.s[start..].bytes().enumerate();
        let mut end = None;
        while let Some((i, b)) = bytes.next() {
            match b {
                b'\\' => {
                    bytes.next();
                }
                b'{' => depth += 1,
                b'}' if depth == 0 => break,
                b'}' => depth -= 1,
                b']' if depth == 0 => {
                    end = Some(start + i);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { return Err(self.error("A ] is missing")) };
        let whole = self.s;
        self.s = &whole[..end];
        self.at = start;
        let read = self.list();
        self.s = whole;
        let (nodes, by) = read?;
        if by != End::Source {
            return Err(self.unexpected(by));
        }
        self.slot(Slot::Optional);
        self.at = end + 1;
        Ok(Some(nodes))
    }

    /// The text of `{…}` exactly as written.
    fn raw(&mut self, of: &str) -> Parsed<&'a str> {
        self.skip_space();
        if !self.eat('{') {
            return Err(self.error(format!("\\{of} needs something in braces")));
        }
        let start = self.at;
        let mut depth = 0usize;
        let mut bytes = self.s[start..].bytes().enumerate();
        while let Some((i, b)) = bytes.next() {
            match b {
                b'\\' => {
                    bytes.next();
                }
                b'{' => depth += 1,
                b'}' if depth == 0 => {
                    self.at = start + i + 1;
                    return Ok(&self.s[start..start + i]);
                }
                b'}' => depth -= 1,
                _ => {}
            }
        }
        Err(self.error("A } is missing"))
    }

    /// A length such as `2em`, `4pt` or `18mu`, in ems.
    fn length(&self, s: &str) -> Parsed<f32> {
        let s = s.trim();
        let digits = s.bytes().take_while(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+')).count();
        let n: f32 = s[..digits].parse().map_err(|_| self.error("This isn't a length"))?;
        let unit = match s[digits..].trim() {
            "em" => 1.0,
            "ex" => 0.45,
            "mu" => 1.0 / 18.0,
            "pt" => 0.1,
            "px" => 0.075,
            "mm" => 0.285,
            "cm" => 2.85,
            "in" => 7.2,
            _ => return Err(self.error("Use a length in em, ex, mu, pt, px, mm, cm or in")),
        };
        Ok((n * unit).clamp(-20.0, 20.0))
    }

    /// The bracket after `\left`, `\big` and the like.
    fn bracket(&mut self, of: &str) -> Parsed<Option<char>> {
        self.skip_space();
        let none = || format!("\\{of} needs a bracket after it");
        let Some(c) = self.peek() else { return Err(self.error(none())) };
        if c != '\\' {
            self.at += c.len_utf8();
            return match c {
                '.' => Ok(None),
                '<' => Ok(Some('⟨')),
                '>' => Ok(Some('⟩')),
                '(' | ')' | '[' | ']' | '|' | '/' | '⟨' | '⟩' | '⌊' | '⌋' | '⌈' | '⌉' | '‖' => Ok(Some(c)),
                _ => Err(self.error(none())),
            };
        }
        let name = self.command();
        Ok(Some(match name {
            "{" | "lbrace" => '{',
            "}" | "rbrace" => '}',
            "|" | "Vert" | "lVert" | "rVert" | "parallel" => '‖',
            "vert" | "lvert" | "rvert" | "mid" => '|',
            "backslash" => '\\',
            "langle" | "rangle" | "lfloor" | "rfloor" | "lceil" | "rceil" | "uparrow" | "downarrow" | "updownarrow" | "Uparrow"
            | "Downarrow" | "Updownarrow" | "lbrack" | "rbrack" | "llbracket" | "rrbracket" | "lgroup" | "rgroup" => {
                symbol(name).map_or('|', |s| s.0)
            }
            _ => return Err(self.error(none())),
        }))
    }

    fn atom(&mut self) -> Parsed<Option<Node>> {
        self.count()?;
        self.skip_space();
        let Some(c) = self.peek() else { return Ok(None) };
        if c == '\\' {
            return self.construct();
        }
        self.at += c.len_utf8();
        let class = class_of(c);
        Ok(Some(match c {
            '{' => {
                let start = self.at - 1;
                let mut nodes = self.braced()?;
                let end = self.at;
                if let (Some(row), [Node::Stop(at)]) = (self.places().and_then(|p| p.rows.last_mut()), nodes.as_mut_slice()) {
                    (row.slot, row.start, row.end, *at) = (Slot::Hole, start, end, start);
                }
                Node::Group(nodes)
            }
            '~' => Node::Space(0.25),
            '-' => Node::Symbol('−', Class::Bin),
            '*' => Node::Symbol('∗', Class::Bin),
            '$' => return Err(self.error("A $ ends the equation: write \\$ for a dollar sign")),
            '#' => return Err(self.error("Write \\# for a hash sign")),
            c if c.is_control() => return Err(self.error("This character can't be in an equation")),
            c => Node::Symbol(styled(c, self.alphabet), class.unwrap_or(Class::Ord)),
        }))
    }

    /// `f` with letters in another alphabet.
    fn lettered(&mut self, name: &str, alphabet: Alphabet) -> Parsed<Node> {
        let was = std::mem::replace(&mut self.alphabet, alphabet);
        self.skip_space();
        // One letter, as in \mathbb{R}, is a symbol like any other.
        let mut inside = self.rest().chars();
        let one = inside.next() != Some('{') || (inside.next().is_some_and(char::is_alphanumeric) && inside.next() == Some('}'));
        let body = if one { self.as_one(|p| p.argument(name)) } else { self.argument(name) };
        self.alphabet = was;
        Ok(Node::Group(body?))
    }

    /// What the command here makes.
    fn construct(&mut self) -> Parsed<Option<Node>> {
        let start = self.at;
        let name = self.command();
        let accented = match name {
            "hat" => Some(('\u{302}', false)),
            "widehat" => Some(('\u{302}', true)),
            "tilde" => Some(('\u{303}', false)),
            "widetilde" => Some(('\u{303}', true)),
            "check" => Some(('\u{30c}', false)),
            "widecheck" => Some(('\u{30c}', true)),
            "bar" => Some(('\u{304}', false)),
            "vec" => Some(('\u{20d7}', false)),
            "dot" => Some(('\u{307}', false)),
            "ddot" => Some(('\u{308}', false)),
            "dddot" => Some(('\u{20db}', false)),
            "acute" => Some(('\u{301}', false)),
            "grave" => Some(('\u{300}', false)),
            "breve" => Some(('\u{306}', false)),
            "mathring" => Some(('\u{30a}', false)),
            _ => None,
        };
        if let Some((mark, wide)) = accented {
            return Ok(Some(Node::Accent { mark, over: self.argument(name)?, wide }));
        }
        let stretched = match name {
            "overline" => Some((Mark::Line, true)),
            "underline" | "underbar" => Some((Mark::Line, false)),
            "overbrace" => Some((Mark::Symbol('⏞'), true)),
            "underbrace" => Some((Mark::Symbol('⏟'), false)),
            "overbracket" => Some((Mark::Symbol('⎴'), true)),
            "underbracket" => Some((Mark::Symbol('⎵'), false)),
            "overrightarrow" => Some((Mark::Symbol('→'), true)),
            "overleftarrow" => Some((Mark::Symbol('←'), true)),
            "overleftrightarrow" => Some((Mark::Symbol('↔'), true)),
            "underrightarrow" => Some((Mark::Symbol('→'), false)),
            "underleftarrow" => Some((Mark::Symbol('←'), false)),
            _ => None,
        };
        if let Some((mark, above)) = stretched {
            return Ok(Some(Node::Stretch { mark, body: self.argument(name)?, above }));
        }
        let alphabet = match name {
            "mathrm" | "mathup" | "rm" => Some(Alphabet::Upright),
            "mathbf" | "bf" | "bold" => Some(Alphabet::Bold),
            "mathit" | "it" => Some(Alphabet::Italic),
            "mathnormal" => Some(Alphabet::Normal),
            "boldsymbol" | "bm" | "pmb" | "mathbfit" => Some(Alphabet::BoldItalic),
            "mathbb" | "Bbb" => Some(Alphabet::Double),
            "mathcal" | "mathscr" | "cal" => Some(Alphabet::Script),
            "mathfrak" | "frak" => Some(Alphabet::Fraktur),
            "mathsf" | "sf" => Some(Alphabet::Sans),
            "mathtt" | "tt" => Some(Alphabet::Mono),
            _ => None,
        };
        if let Some(alphabet) = alphabet {
            if matches!(name, "rm" | "bf" | "it" | "cal" | "sf" | "tt" | "frak") {
                // For the rest of the group.
                self.alphabet = alphabet;
                return Ok(None);
            }
            return self.lettered(name, alphabet).map(Some);
        }
        let big = |n: f32, class| Some((n, class));
        let sized = match name {
            "big" => big(1.2, Class::Ord),
            "Big" => big(1.8, Class::Ord),
            "bigg" => big(2.4, Class::Ord),
            "Bigg" => big(3.0, Class::Ord),
            "bigl" => big(1.2, Class::Open),
            "Bigl" => big(1.8, Class::Open),
            "biggl" => big(2.4, Class::Open),
            "Biggl" => big(3.0, Class::Open),
            "bigr" => big(1.2, Class::Close),
            "Bigr" => big(1.8, Class::Close),
            "biggr" => big(2.4, Class::Close),
            "Biggr" => big(3.0, Class::Close),
            "bigm" => big(1.2, Class::Rel),
            "Bigm" => big(1.8, Class::Rel),
            "biggm" => big(2.4, Class::Rel),
            "Biggm" => big(3.0, Class::Rel),
            _ => None,
        };
        if let Some((height, class)) = sized {
            return Ok(Some(Node::Big(self.bracket(name)?, height, class)));
        }
        let classed = match name {
            "mathord" => Some(Class::Ord),
            "mathop" => Some(Class::Op),
            "mathbin" => Some(Class::Bin),
            "mathrel" => Some(Class::Rel),
            "mathopen" => Some(Class::Open),
            "mathclose" => Some(Class::Close),
            "mathpunct" => Some(Class::Punct),
            "mathinner" => Some(Class::Inner),
            _ => None,
        };
        if let Some(class) = classed {
            return Ok(Some(Node::As(class, self.argument(name)?)));
        }
        let fraction = |p: &mut Self, size, line, around| {
            let over = p.argument(name)?;
            Ok(Some(Node::Fraction { over, under: p.argument(name)?, line, size, around }))
        };
        let node = match name {
            "" => return Err(self.error("A \\ at the end needs a command after it")),
            "frac" => return fraction(self, None, true, None),
            "dfrac" | "cfrac" => return fraction(self, Some(Size::Display), true, None),
            "tfrac" => return fraction(self, Some(Size::Text), true, None),
            "binom" => return fraction(self, None, false, Some(('(', ')'))),
            "dbinom" => return fraction(self, Some(Size::Display), false, Some(('(', ')'))),
            "tbinom" => return fraction(self, Some(Size::Text), false, Some(('(', ')'))),
            "sqrt" => {
                let degree = self.optional()?;
                Node::Root { of: self.argument(name)?, degree }
            }
            "left" => {
                let left = self.bracket(name)?;
                match self.list()? {
                    (body, End::Right) => Node::Fence { left, body, right: self.bracket("right")? },
                    (_, End::Source | End::Brace) => return Err(self.error("A \\right is missing")),
                    (_, other) => return Err(self.unexpected(other)),
                }
            }
            "middle" => Node::Middle(self.bracket(name)?),
            "begin" => self.environment()?,
            "text" | "textrm" | "textnormal" | "mbox" | "hbox" | "textup" => self.text(name, Alphabet::Upright)?,
            "textbf" => self.text(name, Alphabet::Bold)?,
            "textit" | "emph" | "textsl" => self.text(name, Alphabet::Italic)?,
            "textsf" => self.text(name, Alphabet::Sans)?,
            "texttt" => self.text(name, Alphabet::Mono)?,
            "operatorname" => {
                let limits = self.eat('*');
                Node::Function(self.words(name, Alphabet::Upright)?, limits)
            }
            "overset" | "stackrel" => {
                let above = Some(self.argument(name)?);
                Node::Stack { base: self.argument(name)?, above, below: None }
            }
            "underset" => {
                let below = Some(self.argument(name)?);
                Node::Stack { base: self.argument(name)?, above: None, below }
            }
            "xrightarrow" | "xleftarrow" | "xleftrightarrow" | "xRightarrow" | "xLeftarrow" | "xLeftrightarrow" | "xmapsto"
            | "xhookrightarrow" | "xhookleftarrow" => {
                let mark = match name {
                    "xrightarrow" => '→',
                    "xleftarrow" => '←',
                    "xleftrightarrow" => '↔',
                    "xRightarrow" => '⇒',
                    "xLeftarrow" => '⇐',
                    "xLeftrightarrow" => '⇔',
                    "xmapsto" => '↦',
                    "xhookrightarrow" => '↪',
                    _ => '↩',
                };
                let below = self.optional()?.unwrap_or_default();
                Node::Arrow { mark, above: self.argument(name)?, below }
            }
            "substack" => {
                self.skip_space();
                if !self.eat('{') {
                    return Err(self.error("\\substack needs something in braces"));
                }
                let grid = self.grid(false);
                let mut rows = Vec::new();
                loop {
                    let (line, end) = self.list()?;
                    self.cell(grid, rows.len(), 0);
                    rows.push(vec![line]);
                    match end {
                        End::Row => {}
                        End::Brace => break,
                        End::Source => return Err(self.error("A } is missing")),
                        other => return Err(self.unexpected(other)),
                    }
                }
                Node::Table(Table { rows, columns: vec![Align::Center], bars: Vec::new(), rules: Vec::new(), aligned: false, small: true })
            }
            "not" => Node::Struck(self.as_one(|p| p.argument(name))?, Strike::Not),
            "cancel" => Node::Struck(self.argument(name)?, Strike::Up),
            "bcancel" => Node::Struck(self.argument(name)?, Strike::Down),
            "xcancel" => Node::Struck(self.argument(name)?, Strike::Cross),
            "boxed" | "fbox" => Node::Boxed(self.argument(name)?),
            "phantom" => Node::Phantom(self.argument(name)?, true, true),
            "hphantom" => Node::Phantom(self.argument(name)?, true, false),
            "vphantom" => Node::Phantom(self.argument(name)?, false, true),
            "mathstrut" | "strut" => Node::Phantom(vec![Node::Symbol('(', Class::Ord)], false, true),
            "textcolor" => {
                let rgb = self.color(name)?;
                let mut body = vec![Node::Color(rgb)];
                body.extend(self.argument(name)?);
                Node::Group(body)
            }
            "color" => Node::Color(self.color(name)?),
            "displaystyle" => Node::Size(Size::Display),
            "textstyle" => Node::Size(Size::Text),
            "scriptstyle" => Node::Size(Size::Script),
            "scriptscriptstyle" => Node::Size(Size::ScriptScript),
            "," | "thinspace" => Node::Space(1.0 / 6.0),
            ":" | ">" | "medspace" => Node::Space(2.0 / 9.0),
            ";" | "thickspace" => Node::Space(5.0 / 18.0),
            "!" | "negthinspace" => Node::Space(-1.0 / 6.0),
            "negmedspace" => Node::Space(-2.0 / 9.0),
            "negthickspace" => Node::Space(-5.0 / 18.0),
            " " | "\n" | "\t" | "\r" | "space" | "nobreakspace" => Node::Space(0.25),
            "enspace" | "enskip" => Node::Space(0.5),
            "quad" => Node::Space(1.0),
            "qquad" => Node::Space(2.0),
            "hspace" | "hskip" | "kern" | "mkern" | "mskip" => {
                self.eat('*');
                self.skip_space();
                let length = if self.peek() == Some('{') {
                    self.raw(name)?
                } else {
                    let rest = self.rest();
                    let digits = rest.bytes().take_while(|b| !b.is_ascii_alphabetic()).count();
                    let end = digits + rest[digits..].bytes().take(2).take_while(u8::is_ascii_alphabetic).count();
                    self.at += end;
                    &rest[..end]
                };
                Node::Space(self.length(length)?)
            }
            "bmod" => Node::As(Class::Bin, vec![Node::Text("mod".into())]),
            "mod" => Node::Group(vec![Node::Space(0.5), Node::Text("mod".into()), Node::Space(1.0 / 3.0)]),
            "pmod" => {
                let mut body = vec![Node::Space(0.5), Node::Symbol('(', Class::Open), Node::Text("mod".into()), Node::Space(1.0 / 3.0)];
                body.extend(self.argument(name)?);
                body.push(Node::Symbol(')', Class::Close));
                Node::Group(body)
            }
            "tag" => {
                self.eat('*');
                Node::Group(vec![Node::Space(2.0), Node::Text(format!("({})", self.words(name, Alphabet::Upright)?))])
            }
            // These number or name an equation, which changes nothing here.
            "label" => {
                self.raw(name)?;
                return Ok(None);
            }
            "nonumber" | "notag" | "limits" | "nolimits" | "allowbreak" | "nobreak" | "relax" | "protect" | "ensuremath" | "hfill" => return Ok(None),
            "hline" => return Err(self.error("\\hline only works at the start of a table's row")),
            "{" => Node::Symbol('{', Class::Open),
            "}" => Node::Symbol('}', Class::Close),
            "|" => Node::Symbol('‖', Class::Ord),
            "$" | "%" | "#" | "&" | "_" => Node::Symbol(name.chars().next().unwrap_or(' '), Class::Ord),
            "varGamma" | "varDelta" | "varTheta" | "varLambda" | "varXi" | "varPi" | "varSigma" | "varUpsilon" | "varPhi" | "varPsi" | "varOmega" => {
                let c = symbol(&name[3..]).map_or(' ', |s| s.0);
                Node::Symbol(styled(c, Alphabet::Italic), Class::Ord)
            }
            _ => {
                if let Some((c, class)) = symbol(name) {
                    Node::Symbol(styled(c, self.alphabet), class)
                } else if let Some((_, shown, limits)) = FUNCTIONS.iter().find(|f| f.0 == name) {
                    Node::Function((*shown).to_owned(), *limits)
                } else {
                    self.at = start;
                    return Err(self.error(format!("\\{name} isn't a command Magnetite knows")));
                }
            }
        };
        Ok(Some(node))
    }

    fn color(&mut self, of: &str) -> Parsed<[u8; 3]> {
        let name = self.raw(of)?.trim();
        color(name).ok_or_else(|| self.error("Use a colour such as red or #3366cc"))
    }

    /// `\text{…}` and the like.
    fn text(&mut self, of: &str, alphabet: Alphabet) -> Parsed<Node> {
        if self.places().is_none() {
            return Ok(Node::Text(self.words(of, alphabet)?));
        }
        let mut row = Row { start: 0, end: 0, items: Vec::new(), slot: Slot::Words };
        let mut out = Vec::new();
        let words = self.words_each(of, alphabet, |(start, end), c| {
            row.items.push(Item { start, end, class: None, base: None });
            out.push(Node::Stop(start));
            out.push(Node::Text(c.to_string()));
        })?;
        row.start = self.at - 1 - words;
        self.end_row(row, &mut out);
        Ok(Node::As(Class::Ord, out))
    }

    /// The words of `\text{…}`, in an alphabet.
    fn words(&mut self, of: &str, alphabet: Alphabet) -> Parsed<String> {
        let mut out = String::new();
        self.words_each(of, alphabet, |_, c| out.push(c))?;
        Ok(out)
    }

    /// `each` gets the characters to show, and which bytes each is. Returns the
    /// length of the source in the braces.
    fn words_each(&mut self, of: &str, alphabet: Alphabet, mut each: impl FnMut((usize, usize), char)) -> Parsed<usize> {
        let raw = self.raw(of)?;
        let first = self.at - 1 - raw.len();
        let (mut length, mut spaced) = (0, false);
        let mut chars = raw.char_indices();
        while let Some((at, c)) = chars.next() {
            let again = spaced;
            let mut out = |c: char, bytes: usize| {
                length += c.len_utf8();
                spaced = c == ' ';
                each((first + at, first + at + bytes), c);
            };
            match c {
                '\\' => match chars.next().map(|(_, c)| c) {
                    Some(c) if c.is_ascii_alphabetic() => return Err(self.error(format!("A command can't be in \\{of}"))),
                    Some(',') => out('\u{2009}', 2),
                    Some(c) => out(c, 1 + c.len_utf8()),
                    None => {}
                },
                '{' | '}' => {}
                '~' => out('\u{a0}', 1),
                '\'' => out('’', 1),
                c if c.is_whitespace() => {
                    if !again {
                        out(' ', c.len_utf8());
                    }
                }
                c if c.is_control() => {}
                c => out(styled(c, alphabet), c.len_utf8()),
            }
        }
        for _ in 0..length / 8 {
            self.count()?;
        }
        Ok(raw.len())
    }

    /// A row's own extra room, `\\[2pt]`, which is read and left out.
    fn row_gap(&mut self) -> Parsed<()> {
        self.eat('*');
        let rest = self.rest();
        // Right after the `\\`: a `[` further on is the next row's.
        if let Some(gap) = rest.strip_prefix('[').and_then(|r| r.split_once(']')).filter(|(g, _)| self.length(g).is_ok()) {
            self.at += gap.0.len() + 2;
        }
        Ok(())
    }

    /// `\hline`s at the start of a row.
    fn rules(&mut self, table: &mut Table) {
        loop {
            self.skip_space();
            if self.peek_command() != Some("hline") {
                break;
            }
            self.command();
            table.rules.push(table.rows.len());
        }
    }

    /// Make the table even: an empty line after a last `\\` goes.
    fn finish(&mut self, grid: usize, table: &mut Table) {
        if table.rows.len() > 1 && table.rows.last().is_some_and(|r| r.iter().all(|cell| blank(cell))) {
            table.rows.pop();
            let gone = table.rows.len();
            if let Some(places) = self.places() {
                places.rows.retain(|r| !matches!(r.slot, Slot::Cell { grid: g, row, .. } if (g, row) == (grid, gone)));
            }
        }
        let rows = table.rows.len();
        table.rules.iter_mut().for_each(|r| *r = (*r).min(rows));
        table.rules.dedup();
    }

    /// `\begin{…}` up to its `\end{…}`.
    fn environment(&mut self) -> Parsed<Node> {
        let start = self.at;
        let name = self.raw("begin")?;
        let around = match name.trim_end_matches('*') {
            "pmatrix" => Some((Some('('), Some(')'))),
            "bmatrix" => Some((Some('['), Some(']'))),
            "Bmatrix" => Some((Some('{'), Some('}'))),
            "vmatrix" => Some((Some('|'), Some('|'))),
            "Vmatrix" => Some((Some('‖'), Some('‖'))),
            "cases" | "dcases" => Some((Some('{'), None)),
            "rcases" => Some((None, Some('}'))),
            _ => None,
        };
        let mut table = Table { rows: Vec::new(), columns: Vec::new(), bars: Vec::new(), rules: Vec::new(), aligned: false, small: false };
        match name.trim_end_matches('*') {
            "matrix" | "pmatrix" | "bmatrix" | "Bmatrix" | "vmatrix" | "Vmatrix" => {}
            "smallmatrix" => table.small = true,
            "cases" | "dcases" | "rcases" => table.columns = vec![Align::Left],
            "aligned" | "align" | "alignat" | "alignedat" | "split" | "eqnarray" | "flalign" => {
                table.aligned = true;
                if name.starts_with("aligna") || name.starts_with("alignedat") {
                    self.raw("begin")?;
                }
            }
            "gathered" | "gather" | "equation" | "multline" | "displaymath" | "math" => {
                table.columns = vec![Align::Center];
                table.aligned = true;
            }
            "array" | "subarray" | "tabular" => {
                self.optional()?;
                for c in self.raw("begin{array}")?.chars() {
                    match c {
                        'l' => table.columns.push(Align::Left),
                        'c' => table.columns.push(Align::Center),
                        'r' => table.columns.push(Align::Right),
                        '|' => table.bars.push(table.columns.len()),
                        c if c.is_whitespace() => {}
                        _ => return Err(self.error("Columns are l, c, r and |")),
                    }
                    self.count()?;
                }
            }
            _ => {
                self.at = start;
                return Err(self.error(format!("\\begin{{{name}}} isn't something Magnetite knows")));
            }
        }
        let grid = self.grid(name.contains("matrix") || matches!(name, "array" | "tabular"));
        self.rules(&mut table);
        let mut row = Vec::new();
        loop {
            let (cell, end) = self.list()?;
            self.cell(grid, table.rows.len(), row.len());
            row.push(cell);
            self.count()?;
            match end {
                End::Cell => {}
                End::Row => {
                    table.rows.push(std::mem::take(&mut row));
                    self.row_gap()?;
                    self.rules(&mut table);
                }
                End::Env => {
                    table.rows.push(row);
                    break;
                }
                End::Source => return Err(self.error(format!("\\end{{{name}}} is missing"))),
                other => return Err(self.unexpected(other)),
            }
        }
        let ended = self.raw("end")?;
        if ended != name {
            return Err(self.error(format!("\\begin{{{name}}} ends with \\end{{{ended}}}")));
        }
        self.finish(grid, &mut table);
        let table = Node::Table(table);
        Ok(match around {
            Some((left, right)) => Node::Fence { left, body: vec![table], right },
            None => table,
        })
    }
}

fn symbol(name: &str) -> Option<(char, Class)> {
    let i = SYMBOLS.binary_search_by_key(&name, |s| s.0).ok()?;
    Some((SYMBOLS[i].1, SYMBOLS[i].2))
}

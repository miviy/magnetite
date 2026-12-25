//! Where Vim's motions lead and what its text objects cover, over any
//! [`Surface`]. Nothing here changes the text or remembers anything.

use unicode_segmentation::UnicodeSegmentation;

use super::{Pos, Span, Surface};

/// What a character counts as when words are stepped over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Blank,
    Mark,
    Word,
}

fn class(c: char, big: bool) -> Class {
    if c.is_whitespace() {
        Class::Blank
    } else if big || c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Mark
    }
}

/// A line as the cursor steps through it, one cell for each character as a
/// reader sees it: a letter and its accents, or a joined emoji, is one cell.
pub(super) struct Cells {
    /// Each cell's first character, counted from the start of the line.
    at: Vec<usize>,
    first: Vec<char>,
    /// Characters in the line.
    pub len: usize,
}

impl Cells {
    pub fn new(line: &str) -> Self {
        if line.is_ascii() {
            return Self { at: (0..line.len()).collect(), first: line.chars().collect(), len: line.len() };
        }
        let mut cells = Self { at: Vec::new(), first: Vec::new(), len: 0 };
        for cluster in line.graphemes(true) {
            cells.at.push(cells.len);
            cells.first.extend(cluster.chars().next());
            cells.len += cluster.chars().count();
        }
        cells
    }

    pub fn count(&self) -> usize {
        self.at.len()
    }

    /// The cell holding character `col` (the count when it is past the end).
    pub fn cell(&self, col: usize) -> usize {
        if col >= self.len {
            return self.count();
        }
        self.at.partition_point(|&a| a <= col) - 1
    }

    /// Where cell `i` starts; the line's end for one past the last.
    pub fn col(&self, i: usize) -> usize {
        self.at.get(i).copied().unwrap_or(self.len)
    }

    /// The first character of the last cell, 0 in an empty line.
    pub fn last(&self) -> usize {
        self.at.last().copied().unwrap_or(0)
    }

    fn class(&self, i: usize, big: bool) -> Option<Class> {
        self.first.get(i).map(|&c| class(c, big))
    }

    fn blank(&self, i: usize) -> bool {
        self.class(i, false) == Some(Class::Blank)
    }

    /// The first cell that isn't blank; in a blank line, the last cell.
    pub fn indent(&self) -> usize {
        (0..self.count()).find(|&i| !self.blank(i)).unwrap_or(self.count().saturating_sub(1))
    }

    /// The run of cells of one class around cell `i`.
    fn run(&self, i: usize, big: bool) -> (usize, usize) {
        let class = self.class(i, big);
        let start = (0..i).rev().take_while(|&k| self.class(k, big) == class).last().unwrap_or(i);
        let end = (i..self.count()).take_while(|&k| self.class(k, big) == class).last().map_or(i, |k| k + 1);
        (start, end)
    }
}

pub(super) fn cells(s: &dyn Surface, line: usize) -> Cells {
    Cells::new(&s.line(line))
}

/// Just after the character at `at`; the line's end when there is none.
pub(super) fn after(s: &dyn Surface, at: Pos) -> Pos {
    let c = cells(s, at.line);
    Pos::new(at.line, c.col(c.cell(at.col) + 1))
}

/// The first character of the line that isn't blank.
pub(super) fn first_char(s: &dyn Surface, line: usize) -> Pos {
    let c = cells(s, line);
    Pos::new(line, c.col(c.indent()).min(c.last()))
}

/// A walk over the text, cell by cell and line by line.
struct Walk<'a> {
    s: &'a dyn Surface,
    line: usize,
    cells: Cells,
    i: usize,
    big: bool,
}

impl<'a> Walk<'a> {
    fn new(s: &'a dyn Surface, at: Pos, big: bool) -> Self {
        let cells = cells(s, at.line);
        let i = cells.cell(at.col);
        Self { s, line: at.line, cells, i, big }
    }

    fn pos(&self) -> Pos {
        Pos::new(self.line, self.cells.col(self.i))
    }

    /// The class of the cell here, `None` at a line's end.
    fn class(&self) -> Option<Class> {
        self.cells.class(self.i, self.big)
    }

    fn next_line(&mut self) -> bool {
        if self.line + 1 >= self.s.lines() {
            return false;
        }
        self.line += 1;
        self.cells = cells(self.s, self.line);
        self.i = 0;
        true
    }

    /// To the end of the line above, on its last cell.
    fn line_before(&mut self) -> bool {
        if self.line == 0 {
            return false;
        }
        self.line -= 1;
        self.cells = cells(self.s, self.line);
        self.i = self.cells.count().saturating_sub(1);
        true
    }

    fn back(&mut self) -> bool {
        if self.i > 0 {
            self.i -= 1;
            return true;
        }
        self.line_before()
    }
}

/// `w`: the start of the next word, an empty line counting as one. With
/// `stop`, the last step stays in its line, as an operator's does.
pub(super) fn word_forward(s: &dyn Surface, at: Pos, count: usize, big: bool, stop: bool) -> Pos {
    let mut w = Walk::new(s, at, big);
    for left in (0..count).rev() {
        if let Some(class) = w.class().filter(|&c| c != Class::Blank) {
            while w.class() == Some(class) {
                w.i += 1;
            }
        }
        loop {
            match w.class() {
                Some(Class::Blank) => w.i += 1,
                Some(_) => break,
                None if stop && left == 0 => break,
                None => {
                    if !w.next_line() {
                        return w.pos();
                    }
                    if w.cells.count() == 0 {
                        break;
                    }
                }
            }
        }
    }
    w.pos()
}

/// `e`: the end of the word, the next one's when already there. With `stay`,
/// a word's own end counts for the first step (what `cw` asks for).
pub(super) fn word_end(s: &dyn Surface, at: Pos, count: usize, big: bool, stay: bool) -> Pos {
    let mut w = Walk::new(s, at, big);
    let mut best = w.pos();
    for k in 0..count {
        if !(stay && k == 0) {
            w.i += 1;
        }
        loop {
            match w.class() {
                Some(Class::Blank) => w.i += 1,
                Some(_) => break,
                None => {
                    if !w.next_line() {
                        // No more words: the last character there is.
                        return best.max(Pos::new(w.line, w.cells.last()));
                    }
                }
            }
        }
        let class = w.class();
        while w.cells.class(w.i + 1, big) == class {
            w.i += 1;
        }
        best = w.pos();
    }
    best
}

/// `b`: the start of the word, the one before's when already there.
pub(super) fn word_back(s: &dyn Surface, at: Pos, count: usize, big: bool) -> Pos {
    let mut w = Walk::new(s, at, big);
    for _ in 0..count {
        if !w.back() {
            break;
        }
        while w.class() == Some(Class::Blank) {
            if !w.back() {
                break;
            }
        }
        let class = w.class();
        while class.is_some() && w.i > 0 && w.cells.class(w.i - 1, big) == class {
            w.i -= 1;
        }
    }
    w.pos()
}

/// `ge`: the end of the word before.
pub(super) fn word_end_back(s: &dyn Surface, at: Pos, count: usize, big: bool) -> Pos {
    let mut w = Walk::new(s, at, big);
    for _ in 0..count {
        let class = w.class().filter(|&c| c != Class::Blank);
        let mut within = class.is_some();
        loop {
            within &= w.i > 0;
            if !w.back() {
                return w.pos();
            }
            within &= w.class() == class;
            if !within && w.class() != Some(Class::Blank) {
                break;
            }
        }
    }
    w.pos()
}

/// Where the sentences of a line start (cells). A line's end ends one: a
/// paragraph of a note is one line.
fn sentences(c: &Cells) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut i = c.indent();
    while i < c.count() {
        starts.push(i);
        let mut ended = false;
        while i < c.count() {
            let ch = c.first[i];
            i += 1;
            if c.blank(i - 1) && ended {
                break;
            }
            ended = matches!(ch, '.' | '!' | '?' | '…') || (ended && matches!(ch, ')' | ']' | '"' | '\'' | '”' | '’'));
        }
        while c.blank(i) {
            i += 1;
        }
    }
    starts
}

/// `)` and `(`: the next or last start of a sentence.
pub(super) fn sentence(s: &dyn Surface, at: Pos, count: usize, down: bool) -> Pos {
    let mut at = at;
    for _ in 0..count {
        let c = cells(s, at.line);
        let i = c.cell(at.col);
        let mut here = sentences(&c).into_iter();
        let found = if down { here.find(|&k| k > i) } else { here.rfind(|&k| k < i) };
        if let Some(k) = found {
            at.col = c.col(k);
            continue;
        }
        // Over the blank lines between, which are one stop of their own.
        let from_blank = s.blank(at.line);
        let mut line = at.line;
        loop {
            line = match if down { Some(line + 1).filter(|&l| l < s.lines()) } else { line.checked_sub(1) } {
                Some(l) => l,
                None => return if down { Pos::new(s.lines() - 1, cells(s, s.lines() - 1).len) } else { Pos::default() },
            };
            if !s.blank(line) || !from_blank {
                break;
            }
        }
        let c = cells(s, line);
        let starts = sentences(&c);
        at = Pos::new(line, c.col(if down { starts.first() } else { starts.last() }.copied().unwrap_or(0)));
    }
    at
}

/// `}` and `{`: the next or last blank line, else the end or start of the text.
pub(super) fn paragraph(s: &dyn Surface, line: usize, count: usize, down: bool) -> Pos {
    let last = s.lines() - 1;
    let mut line = line;
    for _ in 0..count {
        let mut seen = false;
        loop {
            let blank = s.blank(line);
            if blank && seen {
                break;
            }
            seen |= !blank;
            if line == if down { last } else { 0 } {
                return if down { Pos::new(last, cells(s, last).len) } else { Pos::default() };
            }
            line = if down { line + 1 } else { line - 1 };
        }
    }
    Pos::new(line, 0)
}

/// `f`, `t`, `F`, `T`: the `count`th `c` in the line. A repeated `t` steps
/// past the one it already stands at.
pub(super) fn find_char(s: &dyn Surface, at: Pos, c: char, forward: bool, till: bool, count: usize, again: bool) -> Option<Pos> {
    let cells = cells(s, at.line);
    let i = cells.cell(at.col);
    let near = usize::from(till && again && count == 1);
    let is = |k: &usize| cells.first[*k] == c;
    let k = if forward {
        (i + 1 + near..cells.count()).filter(is).nth(count - 1)? - usize::from(till)
    } else {
        (0..i.saturating_sub(near)).rev().filter(is).nth(count - 1)? + usize::from(till)
    };
    Some(Pos::new(at.line, cells.col(k)))
}

const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];

/// `%`: the bracket that matches the one here, or the next one in the line.
pub(super) fn matching(s: &dyn Surface, at: Pos) -> Option<Pos> {
    let c = cells(s, at.line);
    let (i, open, close) = (c.cell(at.col)..c.count())
        .find_map(|i| PAIRS.iter().find(|(a, b)| c.first[i] == *a || c.first[i] == *b).map(|&(a, b)| (i, a, b)))?;
    let from = Pos::new(at.line, c.col(i));
    if c.first[i] == open {
        partner(s, from, open, close, true, 1)
    } else {
        partner(s, from, open, close, false, 1)
    }
}

/// The bracket that ends (or, going back, opens) the group around the place
/// just past `from`, `depth` groups out.
fn partner(s: &dyn Surface, from: Pos, open: char, close: char, forward: bool, depth: usize) -> Option<Pos> {
    let (up, down) = if forward { (open, close) } else { (close, open) };
    let mut depth = depth;
    let mut line = from.line;
    let mut first = true;
    loop {
        let text = s.line(line);
        // Most lines hold no bracket at all.
        if text.contains([open, close]) {
            let c = Cells::new(&text);
            let mut step = |i: usize| {
                let ch = c.first[i];
                if ch == up {
                    depth += 1;
                } else if ch == down {
                    depth -= 1;
                }
                depth == 0
            };
            let here = c.cell(from.col);
            let found = if forward {
                (if first { here + 1 } else { 0 }..c.count()).find(|&i| step(i))
            } else {
                (0..if first { here } else { c.count() }).rev().find(|&i| step(i))
            };
            if let Some(i) = found {
                return Some(Pos::new(line, c.col(i)));
            }
        }
        first = false;
        line = if forward { Some(line + 1).filter(|&l| l < s.lines())? } else { line.checked_sub(1)? };
    }
}

/// A thing `i` and `a` select.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Object {
    Word { big: bool },
    Sentence,
    Paragraph,
    Quote(char),
    Pair(char, char),
}

impl Object {
    pub fn new(key: char) -> Option<Self> {
        Some(match key {
            'w' => Object::Word { big: false },
            'W' => Object::Word { big: true },
            's' => Object::Sentence,
            'p' => Object::Paragraph,
            '"' | '\'' | '`' => Object::Quote(key),
            '(' | ')' | 'b' => Object::Pair('(', ')'),
            '[' | ']' => Object::Pair('[', ']'),
            '{' | '}' | 'B' => Object::Pair('{', '}'),
            '<' | '>' => Object::Pair('<', '>'),
            _ => return None,
        })
    }

    /// What it covers at `at`: `count` of them, or that many groups out.
    pub fn span(self, s: &dyn Surface, at: Pos, count: usize, around: bool) -> Option<Span> {
        match self {
            Object::Word { big } => {
                let c = cells(s, at.line);
                let (a, b) = word(&c, c.cell(at.col), count, big, around)?;
                Some(Span::Chars(Pos::new(at.line, c.col(a)), Pos::new(at.line, c.col(b))))
            }
            Object::Sentence => sentence_at(s, at, count, around),
            Object::Paragraph => Some(paragraph_at(s, at.line, count, around)),
            Object::Quote(q) => {
                let c = cells(s, at.line);
                let (a, b) = quoted(&c, c.cell(at.col), q, around)?;
                Some(Span::Chars(Pos::new(at.line, c.col(a)), Pos::new(at.line, c.col(b))))
            }
            Object::Pair(open, close) => pair(s, at, open, close, count, around),
        }
    }
}

/// The words at cell `i`, as cells from..to. A run of spaces is one of them.
fn word(c: &Cells, i: usize, count: usize, big: bool, around: bool) -> Option<(usize, usize)> {
    if c.count() == 0 {
        return None;
    }
    let i = i.min(c.count() - 1);
    let (start, mut end) = c.run(i, big);
    if !around {
        for _ in 1..count {
            if end >= c.count() {
                break;
            }
            end = c.run(end, big).1;
        }
        return Some((start, end));
    }
    // Starting on spaces, each word goes with the spaces before it;
    // starting on a word, with the ones after it.
    let blank_first = c.blank(i);
    let mut spaced = blank_first;
    end = start;
    for _ in 0..count {
        if end >= c.count() {
            break;
        }
        end = c.run(end, big).1;
        spaced = blank_first || c.blank(end);
        if spaced && end < c.count() {
            end = c.run(end, big).1;
        }
    }
    if !spaced && start > 0 && c.blank(start - 1) {
        return Some((c.run(start - 1, big).0, end));
    }
    Some((start, end))
}

fn sentence_at(s: &dyn Surface, at: Pos, count: usize, around: bool) -> Option<Span> {
    let c = cells(s, at.line);
    let starts = sentences(&c);
    let i = c.cell(at.col).min(c.count().saturating_sub(1));
    let k = starts.partition_point(|&a| a <= i).checked_sub(1)?;
    let start = starts[k];
    let mut end = starts.get(k + count).copied().unwrap_or(c.count());
    let mut from = start;
    let spaced = end > 0 && c.blank(end - 1);
    if !around {
        while end > start + 1 && c.blank(end - 1) {
            end -= 1;
        }
    } else if !spaced {
        while from > 0 && c.blank(from - 1) {
            from -= 1;
        }
    }
    Some(Span::Chars(Pos::new(at.line, c.col(from)), Pos::new(at.line, c.col(end))))
}

fn paragraph_at(s: &dyn Surface, line: usize, count: usize, around: bool) -> Span {
    let lines = s.lines();
    let kind = s.blank(line);
    let run_end = |from: usize| {
        let kind = s.blank(from);
        (from..lines).take_while(|&l| s.blank(l) == kind).last().unwrap_or(from)
    };
    let mut first = (0..line).rev().take_while(|&l| s.blank(l) == kind).last().unwrap_or(line);
    let mut last = run_end(line);
    let mut paired = false;
    for k in 0..if around { count * 2 } else { count } {
        if k == 0 {
            continue;
        }
        if last + 1 >= lines {
            break;
        }
        last = run_end(last + 1);
        paired = k % 2 == 1;
    }
    if around && !paired && !kind && first > 0 {
        // Nothing blank below it: the blank lines above go with it.
        first = (0..first).rev().take_while(|&l| s.blank(l)).last().unwrap_or(first);
    }
    Span::Lines(first, last)
}

fn quoted(c: &Cells, i: usize, q: char, around: bool) -> Option<(usize, usize)> {
    let escaped = |k: usize| (0..k).rev().take_while(|&j| c.first[j] == '\\').count() % 2 == 1;
    let quotes: Vec<usize> = (0..c.count()).filter(|&k| c.first[k] == q && !escaped(k)).collect();
    let n = quotes.partition_point(|&k| k < i);
    let first = if quotes.get(n) == Some(&i) {
        // On a quote: counting from the line's start says whether it opens.
        n - n % 2
    } else {
        // Between two, else the next ones along the line.
        n.saturating_sub(1)
    };
    let (open, close) = (*quotes.get(first)?, *quotes.get(first + 1)?);
    if !around {
        return Some((open + 1, close));
    }
    let mut end = close + 1;
    while c.blank(end) {
        end += 1;
    }
    let mut start = open;
    if end == close + 1 {
        while start > 0 && c.blank(start - 1) {
            start -= 1;
        }
    }
    Some((start, end))
}

fn pair(s: &dyn Surface, at: Pos, open: char, close: char, count: usize, around: bool) -> Option<Span> {
    let c = cells(s, at.line);
    let here = c.first.get(c.cell(at.col)).copied();
    let start = if here == Some(open) {
        if count > 1 {
            partner(s, at, open, close, false, count - 1)?
        } else {
            at
        }
    } else {
        partner(s, at, open, close, false, count)?
    };
    let end = partner(s, start, open, close, true, 1)?;
    if around {
        return Some(Span::Chars(start, after(s, end)));
    }
    let mut from = after(s, start);
    let mut to = end;
    if from.line < end.line {
        let opens_line = from.col >= cells(s, from.line).len;
        let closes_line = cells(s, end.line).indent() == cells(s, end.line).cell(end.col);
        if opens_line && closes_line {
            // The brackets have lines of their own: the lines between.
            return Some(if start.line + 1 < end.line {
                Span::Lines(start.line + 1, end.line - 1)
            } else {
                Span::Chars(from, from)
            });
        }
        if opens_line {
            from = Pos::new(from.line + 1, 0);
        } else if closes_line {
            to = Pos::new(end.line - 1, cells(s, end.line - 1).len);
        }
    }
    Some(Span::Chars(from, to.max(from)))
}

/// What a search looks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Query {
    pub text: String,
    /// Only whole words (what `*` asks for).
    pub whole: bool,
    /// Capitals matter: one was typed.
    pub cased: bool,
}

impl Query {
    pub fn typed(text: &str) -> Self {
        Self { text: text.to_owned(), whole: false, cased: text.chars().any(char::is_uppercase) }
    }

    /// Whether bytes `hit` of `text`, found without regard to case or words,
    /// are a match.
    pub fn accepts(&self, text: &str, hit: &std::ops::Range<usize>) -> bool {
        let word = |c: Option<char>| c.is_some_and(|c| class(c, false) == Class::Word);
        let whole = || !word(text[..hit.start].chars().next_back()) && !word(text[hit.end..].chars().next());
        (!self.cased || text[hit.clone()] == self.text) && (!self.whole || whole())
    }

    fn fold(&self, c: char) -> char {
        if self.cased {
            return c;
        }
        let mut lower = c.to_lowercase();
        match (lower.next(), lower.next()) {
            (Some('ς'), None) => 'σ',
            (Some(l), None) => l,
            _ => c,
        }
    }

    /// Where it is in a line: the characters each match starts and ends at.
    /// One may start in another, as in Vim.
    pub fn hits(&self, line: &str) -> Vec<(usize, usize)> {
        let needle: Vec<char> = self.text.chars().map(|c| self.fold(c)).collect();
        let mut hits = Vec::new();
        if needle.is_empty() || line.len() < needle.len() {
            return hits;
        }
        let text: Vec<char> = line.chars().map(|c| self.fold(c)).collect();
        let word = |at: Option<&char>| at.is_some_and(|&c| class(c, false) == Class::Word);
        let mut i = 0;
        while i + needle.len() <= text.len() {
            let end = i + needle.len();
            let whole = || !word(i.checked_sub(1).and_then(|p| text.get(p))) && !word(text.get(end));
            if text[i] == needle[0] && text[i..end] == needle[..] && (!self.whole || whole()) {
                hits.push((i, end));
            }
            i += 1;
        }
        hits
    }
}

/// The next match after `at` (or the last one before it), going round the
/// ends of the text.
pub(super) fn search(s: &dyn Surface, at: Pos, query: &Query, forward: bool) -> Option<Pos> {
    let lines = s.lines();
    for step in 0..=lines {
        let line = if forward { (at.line + step) % lines } else { (at.line + lines - step % lines) % lines };
        let hits = query.hits(&s.line(line));
        let near = |col: usize| match step {
            0 if forward => col > at.col,
            0 => col < at.col,
            _ => true,
        };
        let mut starts = hits.iter().map(|h| h.0).filter(|&c| near(c));
        if let Some(col) = if forward { starts.next() } else { starts.next_back() } {
            return Some(Pos::new(line, col));
        }
    }
    None
}

/// The word `*` looks for: the one at the cursor, or the next in the line.
pub(super) fn word_under(s: &dyn Surface, at: Pos) -> Option<(Pos, Query)> {
    let line = s.line(at.line);
    let c = Cells::new(&line);
    let from = c.cell(at.col);
    let of = |class: Class| (from..c.count()).find(|&i| c.class(i, false) == Some(class));
    let i = of(Class::Word).or_else(|| of(Class::Mark))?;
    let (a, b) = c.run(i, false);
    let text: String = line.chars().skip(c.col(a)).take(c.col(b) - c.col(a)).collect();
    let whole = c.class(i, false) == Some(Class::Word);
    Some((Pos::new(at.line, c.col(a)), Query { text, whole, cased: false }))
}

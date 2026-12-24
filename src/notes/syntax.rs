//! Colours for code: which parts of it are words, strings, numbers and
//! comments, in the languages people write notes about.
//!
//! This is a reader of tokens, not a parser: it goes over the code once, from
//! the start, and keeps no more than what the last word was. That is enough
//! to colour code well, costs a fraction of a frame for thousands of lines,
//! and can't fail: whatever it is given (half-typed code, another language, a
//! binary file) it returns ranges on character boundaries, in order. What the
//! languages are made of is in [`languages`].
use std::{borrow::Cow, collections::HashMap, ops::Range, sync::OnceLock};

mod languages;

pub(crate) use languages::Language;
use languages::{Escape, Grammar, Lexer, Quote, LANGUAGES};

/// What a coloured part of the code is. Anything else is plain text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Tok {
    Comment,
    String,
    /// Numbers, and values with a name (`true`, `None`).
    Number,
    Keyword,
    /// Types, and variables where they have a mark of their own (`$HOME`).
    Type,
    /// Functions, commands and the keys of data.
    Function,
    /// A line a patch adds.
    Added,
    /// A line a patch takes out.
    Removed,
}

/// Coloured byte ranges of the code: in order, never touching the same byte,
/// each on character boundaries.
pub(crate) type Spans = Vec<(Range<usize>, Tok)>;

/// Every language there is, in the picker's order.
pub(crate) fn all() -> &'static [Language] {
    LANGUAGES
}

/// Longest language name kept from what someone types in the picker.
const NAME_CHARS: usize = 40;

/// Byte range of the language in a fence's info string: `python` in
/// `python title="x"`, `rust` in `rust,ignore`, `r` in `{r, echo=FALSE}` and
/// `python` in `{.python .numberLines}`.
fn word(info: &str) -> Range<usize> {
    let start = info.find(|c: char| !(c.is_whitespace() || matches!(c, '{' | '.'))).unwrap_or(info.len());
    let len = info[start..].find(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}' | ':' | ';')).unwrap_or(info.len() - start);
    start..start + len
}

/// The language named in a fence's info string, as written there.
pub(crate) fn named(info: &str) -> &str {
    &info[word(info)]
}

/// `info` with its language changed to `name` (empty for plain text). Whatever
/// else stands there, which other apps may read, stays.
pub(crate) fn renamed(info: &str, name: &str) -> String {
    let at = word(info);
    // A backtick would end the fence, a space the name.
    let name: String = name.trim().chars().map(|c| if c.is_whitespace() || c == ',' { '-' } else { c }).filter(|c| !matches!(c, '`' | '{' | '}')).take(NAME_CHARS).collect();
    let rest = !info[..at.start].trim().is_empty() || !info[at.end..].trim().is_empty();
    // Without a name the rest would be read as one.
    let name = if name.is_empty() && rest { "text" } else { name.as_str() };
    format!("{}{name}{}", &info[..at.start], &info[at.end..])
}

/// The language called `name`: its id, another name or a file extension.
pub(crate) fn find(name: &str) -> Option<&'static Language> {
    static NAMES: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let mut map = HashMap::new();
        for (i, l) in LANGUAGES.iter().enumerate() {
            for name in std::iter::once(&l.id).chain(l.names) {
                map.insert(*name, i);
            }
        }
        map
    });
    if name.is_empty() || name.len() > NAME_CHARS {
        return None;
    }
    let i = match names.get(name) {
        Some(i) => *i,
        None => *names.get(name.to_lowercase().as_str())?,
    };
    LANGUAGES.get(i)
}

/// The language of a code block with this info string, if it is one of ours.
pub(crate) fn of_block(info: &str) -> Option<&'static Language> {
    find(named(info))
}

/// What to call the language of a code block with this info string: its name,
/// or what is written there when it's none of ours.
pub(crate) fn label(info: &str) -> Cow<'_, str> {
    let name = named(info);
    match find(name) {
        Some(l) => Cow::Borrowed(l.name),
        None if name.is_empty() || matches!(name, "text" | "txt" | "plain" | "plaintext" | "none") => Cow::Borrowed(PLAIN),
        None => Cow::Borrowed(name),
    }
}

/// What a code block without a language is called.
pub(crate) const PLAIN: &str = "Plain text";

/// Languages whose name starts with `typed`, or that go by it, before those
/// that only have it somewhere in a name.
pub(crate) fn search(typed: &str) -> Vec<&'static Language> {
    let typed = typed.trim().to_lowercase();
    if typed.is_empty() {
        return LANGUAGES.iter().collect();
    }
    let rank = |l: &Language| {
        let name = l.name.to_lowercase();
        if name == typed || l.id == typed || l.names.contains(&typed.as_str()) {
            Some(0)
        } else if name.starts_with(&typed) || l.id.starts_with(&typed) {
            Some(1)
        } else if l.names.iter().any(|n| n.starts_with(&typed)) {
            Some(2)
        } else if name.contains(&typed) {
            Some(3)
        } else {
            None
        }
    };
    let mut found: Vec<(u8, &Language)> = LANGUAGES.iter().filter_map(|l| Some((rank(l)?, l))).collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, l)| l).collect()
}

/// The coloured parts of `code`.
pub(crate) fn spans(language: &Language, code: &str) -> Spans {
    let mut lex = Lex { s: code, b: code.as_bytes(), i: 0, out: Vec::with_capacity(code.len() / 12) };
    match &language.lexer {
        Lexer::Words(g) => lex.words(g, words_of(language, g)),
        Lexer::Shell(session) => lex.shell(*session),
        Lexer::Markup => lex.markup(),
        Lexer::Css => lex.css(),
        Lexer::Yaml => lex.yaml(),
        Lexer::Config => lex.config(),
        Lexer::Markdown => lex.markdown(),
        Lexer::Diff => lex.diff(),
        Lexer::Latex => lex.latex(),
        Lexer::Make => lex.make(),
        Lexer::Docker => lex.docker(),
    }
    lex.out
}

type Words = HashMap<&'static str, Tok>;

/// A language's words, put in a map the first time it is used.
fn words_of(language: &Language, g: &Grammar) -> &'static Words {
    static MAPS: [OnceLock<Words>; LANGUAGES.len()] = [const { OnceLock::new() }; LANGUAGES.len()];
    static NONE: OnceLock<Words> = OnceLock::new();
    let at = LANGUAGES.iter().position(|l| l.id == language.id);
    at.and_then(|i| MAPS.get(i)).unwrap_or(&NONE).get_or_init(|| {
        let kinds = [(g.types, Tok::Type), (g.values, Tok::Number), (g.keywords, Tok::Keyword)];
        kinds.iter().flat_map(|(words, tok)| words.split(' ').filter(|w| !w.is_empty()).map(move |w| (w, *tok))).collect()
    })
}

/// Words after which a name is a function's, or a type's.
const NAMES_FUNCTION: &[&str] = &["def", "defmacro", "defp", "defun", "defn", "fn", "fun", "func", "function", "macro", "sub", "proc", "procedure"];
const NAMES_TYPE: &[&str] = &[
    "class", "defmodule", "enum", "extension", "impl", "interface", "message", "module", "namespace", "newtype", "object", "package", "protocol", "record", "service",
    "struct", "trait", "type", "typealias", "union",
];

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}

/// Bytes of a name. Every byte of a character outside ASCII counts, so what
/// ends a name (or anything else here) is always ASCII and ranges fall
/// between characters.
fn is_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

fn starts_name(c: u8) -> bool {
    is_name(c) && !c.is_ascii_digit()
}

struct Lex<'a> {
    s: &'a str,
    /// The code read: all of `s`, or up to where a part in another language
    /// (a script in a web page) ends.
    b: &'a [u8],
    i: usize,
    out: Spans,
}

impl Lex<'_> {
    fn at(&self, i: usize) -> u8 {
        self.b.get(i).copied().unwrap_or(0)
    }

    fn starts(&self, i: usize, with: &str) -> bool {
        // Most calls fail on the first byte.
        with.as_bytes().first() == self.b.get(i) && self.b.get(i..).is_some_and(|b| b.starts_with(with.as_bytes()))
    }

    fn text(&self, range: Range<usize>) -> &str {
        self.s.get(range).unwrap_or("")
    }

    fn push(&mut self, range: Range<usize>, tok: Tok) {
        if range.is_empty() {
            return;
        }
        match self.out.last_mut() {
            Some((last, t)) if *t == tok && last.end == range.start => last.end = range.end,
            _ => self.out.push((range, tok)),
        }
    }

    /// Colour everything from here to `end` and go on there.
    fn take(&mut self, end: usize, tok: Tok) {
        let end = end.min(self.b.len());
        self.push(self.i..end, tok);
        self.i = end.max(self.i);
    }

    /// Where the line holding `i` ends (at its line break, or the code's end).
    fn eol(&self, i: usize) -> usize {
        let i = i.min(self.b.len());
        self.b[i..].iter().position(|&c| c == b'\n').map_or(self.b.len(), |n| i + n)
    }

    /// The first byte from `i` on for which `stop` holds.
    fn until(&self, i: usize, stop: impl Fn(u8) -> bool) -> usize {
        let i = i.min(self.b.len());
        self.b[i..].iter().position(|&c| stop(c)).map_or(self.b.len(), |n| i + n)
    }

    /// After spaces and tabs.
    fn skip_blanks(&self, i: usize) -> usize {
        self.until(i, |c| !matches!(c, b' ' | b'\t'))
    }

    /// Just after the next `mark`, or the code's end.
    fn after(&self, i: usize, mark: &str) -> usize {
        let i = i.min(self.b.len());
        let mark = mark.as_bytes();
        let Some(&first) = mark.first() else { return i };
        let mut at = i;
        while let Some(n) = self.b[at..].iter().position(|&c| c == first) {
            at += n;
            if self.b[at..].starts_with(mark) {
                return at + mark.len();
            }
            at += 1;
        }
        self.b.len()
    }

    /// Where the string `q` whose text starts at `i` ends.
    fn string_end(&self, i: usize, q: &Quote) -> usize {
        let mut j = i;
        while j < self.b.len() {
            let c = self.b[j];
            if c == b'\\' && q.escape == Escape::Backslash {
                j += 2;
            } else if self.starts(j, q.close) {
                j += q.close.len();
                if !(q.escape == Escape::Twice && self.starts(j, q.close)) {
                    return j;
                }
                j += q.close.len();
            } else if c == b'\n' && !q.lines {
                return j;
            } else {
                j += 1;
            }
        }
        self.b.len()
    }

    /// Where the comment whose text starts at `i` ends.
    fn comment_end(&self, i: usize, open: &str, close: &str, nested: bool) -> usize {
        if !nested {
            return self.after(i, close);
        }
        let mut depth = 1usize;
        let mut j = i;
        while j < self.b.len() {
            if self.starts(j, close) {
                j += close.len();
                depth -= 1;
                if depth == 0 {
                    return j;
                }
            } else if self.starts(j, open) {
                j += open.len();
                depth += 1;
            } else {
                j += 1;
            }
        }
        self.b.len()
    }

    /// Where the number at `i` ends: digits of any base, a fraction, an
    /// exponent and a unit or suffix (`0xff`, `1.5e-3`, `10u8`, `2px`).
    fn number_end(&self, i: usize, ticks: bool) -> usize {
        let hex = self.at(i) == b'0' && matches!(self.at(i + 1), b'x' | b'X');
        let mut j = i + 1;
        loop {
            let c = self.at(j);
            let next = self.at(j + 1);
            let more = c.is_ascii_alphanumeric()
                || c == b'_'
                || c == b'.' && next.is_ascii_digit() && self.at(j - 1) != b'.'
                || matches!(c, b'+' | b'-') && !hex && matches!(self.at(j - 1), b'e' | b'E') && next.is_ascii_digit()
                || ticks && c == b'\'' && next.is_ascii_alphanumeric();
            if !more {
                return j.min(self.b.len());
            }
            j += 1;
        }
    }

    /// Code in a language of words, by its grammar.
    fn words(&mut self, g: &Grammar, words: &Words) {
        use languages::*;
        let has = |flag: u32| g.flags & flag != 0;
        // The last byte that wasn't a space (a line break counts as one).
        let mut prev = b'\n';
        let mut first_on_line = true;
        // The last word was one that ends an expression's operator, like
        // `return`: a `/` after it starts a pattern.
        let mut after_keyword = false;
        // The last thing was a name or a type, and not a keyword.
        let mut after_name = false;
        // What the next name is, after `fn` or `class`.
        let mut names: Option<Tok> = None;
        // No pattern on this line closes: not looked for again before here.
        let mut no_pattern_before = 0;
        while self.i < self.b.len() {
            let i = self.i;
            let c = self.b[i];
            if is_space(c) {
                if c == b'\n' {
                    first_on_line = true;
                    prev = b'\n';
                }
                self.i += 1;
                continue;
            }
            let first = std::mem::replace(&mut first_on_line, false);
            let next = self.at(i + 1);
            // The byte right before, and whether a name or value ends there.
            let touching = i > 0 && !is_space(self.b[i - 1]);
            let after_value = touching && (is_name(prev) || matches!(prev, b')' | b']' | b'}' | b'\'' | b'"'));

            if !starts_name(c) {
                if let Some((open, close)) = g.block.iter().find(|(open, _)| self.starts(i, open)) {
                    self.take(self.comment_end(i + open.len(), open, close, g.nested), Tok::Comment);
                    continue;
                }
                // PHP's `#[Attribute]` isn't a comment.
                if g.line.iter().any(|m| self.starts(i, m)) && !(c == b'#' && next == b'[' && has(DOLLAR)) {
                    self.take(self.eol(i), Tok::Comment);
                    continue;
                }
            }
            // A character or a type variable, and `'` as an operator.
            if c == b'\'' {
                if has(TRANSPOSE) && after_value {
                    self.i += 1;
                    prev = c;
                    continue;
                }
                if has(TICK) {
                    let end = match next {
                        b'\\' => self.string_end(i + 1, &Quote { open: "'", close: "'", escape: Escape::Backslash, lines: false }),
                        _ => {
                            let one = self.s.get(i + 1..).and_then(|s| s.chars().next()).map_or(1, char::len_utf8);
                            if self.at(i + 1 + one) == b'\'' { i + one + 2 } else { 0 }
                        }
                    };
                    if end > 0 {
                        self.take(end, Tok::String);
                    } else {
                        self.take(self.until(i + 1, |c| !is_name(c)), Tok::Type);
                    }
                    (prev, after_name, after_keyword, names) = (c, false, false, None);
                    continue;
                }
            }
            if let Some(q) = g.strings.iter().find(|q| self.starts(i, q.open)) {
                let end = self.string_end(i + q.open.len(), q);
                let key = has(KEYS) && self.at(self.until(end, |c| !is_space(c))) == b':';
                self.take(end, if key { Tok::Function } else { Tok::String });
                (prev, after_name, after_keyword, names) = (b'"', false, false, None);
                continue;
            }
            if has(CSHARP) && matches!(c, b'$' | b'@') {
                let mark = self.until(i, |c| !matches!(c, b'$' | b'@'));
                if self.at(mark) == b'"' {
                    let verbatim = self.b[i..mark].contains(&b'@');
                    let escape = if verbatim { Escape::Twice } else { Escape::Backslash };
                    self.take(self.string_end(mark + 1, &Quote { open: "\"", close: "\"", escape, lines: verbatim }), Tok::String);
                    (prev, after_name, after_keyword, names) = (b'"', false, false, None);
                    continue;
                }
            }
            if c.is_ascii_digit() || c == b'.' && next.is_ascii_digit() && !after_value && prev != b'.' {
                self.take(self.number_end(i, has(DIGIT_TICKS)), Tok::Number);
                (prev, after_name, after_keyword, names) = (b'0', false, false, None);
                continue;
            }
            if starts_name(c) || c == b'-' && has(LISP) && starts_name(next) {
                let mut end = i + 1;
                loop {
                    let c = self.at(end);
                    let more = is_name(c)
                        || c == b'-' && has(DASHES) && is_name(self.at(end + 1))
                        || c == b'\'' && has(PRIMES)
                        || has(LISP) && matches!(c, b'*' | b'/' | b'>' | b'<' | b'=' | b'+') && !is_space(c);
                    if !more {
                        break;
                    }
                    end += 1;
                }
                if has(MARKS) && matches!(self.at(end), b'?' | b'!') && self.at(end + 1) != b'=' {
                    end += 1;
                }
                let end = end.min(self.b.len());
                let after = self.at(end);
                // `f"..."`, `r#"..."#`.
                if has(PREFIXES) && end - i <= 3 && c.is_ascii() {
                    if let Some(end) = self.prefixed(end, g, has(RUST)) {
                        self.take(end, Tok::String);
                        (prev, after_name, after_keyword, names) = (b'"', false, false, None);
                        continue;
                    }
                }
                let word = self.text(i..end);
                let found = match words.get(word) {
                    None if has(ANY_CASE) && word.is_ascii() && word.len() <= NAME_CHARS => words.get(word.to_ascii_lowercase().as_str()),
                    found => found,
                };
                // `x.type` is a name, though `type` is a word of the language.
                let member = prev == b'.' && !(i > 1 && self.b[i - 2] == b'.') && word != "await";
                let called = !has(NO_CALLS | LISP) && self.at(self.skip_blanks(end)) == b'(' && self.skip_blanks(end) <= end + 1;
                let capital = has(CAPITALS) && c.is_ascii_uppercase() && (end == i + 1 || self.b[i..end].iter().any(u8::is_ascii_lowercase));
                let tok = match found {
                    // Lisp calls whatever comes first, words included.
                    Some(Tok::Type) if has(ANY_CASE) && called && !has(DOLLAR) => Some(Tok::Function),
                    Some(tok) if !member => Some(*tok),
                    _ if names.is_some() => names,
                    _ if has(RUST) && after == b'!' && matches!(self.at(self.skip_blanks(end + 1)), b'(' | b'[' | b'{') => {
                        self.take(end + 1, Tok::Function);
                        (prev, after_name, after_keyword, names) = (b'!', false, false, None);
                        continue;
                    }
                    _ if called && (member || after_name) => Some(Tok::Function),
                    _ if capital => Some(Tok::Type),
                    _ if called => Some(Tok::Function),
                    _ if has(LISP) && prev == b'(' => Some(Tok::Function),
                    _ => None,
                };
                let keyword = tok == Some(Tok::Keyword);
                names = match word {
                    _ if !keyword => None,
                    w if NAMES_FUNCTION.contains(&w) => Some(Tok::Function),
                    w if NAMES_TYPE.contains(&w) => Some(Tok::Type),
                    _ => None,
                };
                match tok {
                    Some(tok) => self.take(end, tok),
                    None => self.i = end,
                }
                (prev, after_name, after_keyword) = (b'a', !keyword, keyword);
                continue;
            }
            // Marks that say what the name after them is.
            let marked = match c {
                b'@' if has(AT) && !after_value && starts_name(next) => {
                    Some((self.until(i + 1, |c| !(is_name(c) || c == b'.')), Tok::Function))
                }
                b'$' if has(DOLLAR) => {
                    let end = match next {
                        b'{' => self.until(i + 2, |c| matches!(c, b'}' | b'\n')) + 1,
                        c if is_name(c) => self.until(i + 1, |c| !is_name(c)),
                        _ => i + 1,
                    };
                    Some((end, Tok::Type))
                }
                b':' if has(SYMBOLS) && !after_value && prev != b':' && starts_name(next) => {
                    Some((self.until(i + 1, |c| !(is_name(c) || c == b'-' && has(DASHES))), Tok::Number))
                }
                b'#' if has(RUST) && (next == b'[' || next == b'!' && self.at(i + 2) == b'[') || c == b'#' && has(DOLLAR) && next == b'[' => {
                    let name = self.until(i, |c| c == b'[') + 1;
                    Some((self.until(name, |c| !(is_name(c) || c == b':')), Tok::Function))
                }
                b'#' if has(DIRECTIVES) && first => {
                    let name = self.skip_blanks(i + 1);
                    let end = self.until(name, |c| !is_name(c));
                    if matches!(self.text(name..end), "include" | "import") {
                        self.take(end, Tok::Keyword);
                        let file = self.skip_blanks(end);
                        if self.at(file) == b'<' {
                            self.i = file;
                            self.take(self.until(file, |c| matches!(c, b'>' | b'\n')) + 1, Tok::String);
                        }
                        (prev, after_name, after_keyword, names) = (b'a', false, false, None);
                        continue;
                    }
                    Some((end, Tok::Keyword))
                }
                b'<' if has(TAGS) && (!after_value || prev == b'}') => {
                    let name = if next == b'/' { i + 2 } else { i + 1 };
                    let end = self.until(name, |c| !(is_name(c) || matches!(c, b'.' | b':' | b'-')));
                    if next == b'/' || end > name && starts_name(self.at(name)) {
                        self.i = name;
                        self.take(end, Tok::Keyword);
                        (prev, after_name, after_keyword, names) = (b'a', false, false, None);
                        continue;
                    }
                    None
                }
                b'/' if has(REGEX) && i >= no_pattern_before && (after_keyword || matches!(prev, b'\n' | b'(' | b',' | b'=' | b':' | b'[' | b'!' | b'&' | b'|' | b'?' | b'{' | b'}' | b';' | b'~')) => {
                    match self.pattern_end(i + 1) {
                        Some(end) => Some((end, Tok::String)),
                        None => {
                            no_pattern_before = self.eol(i);
                            None
                        }
                    }
                }
                _ => None,
            };
            match marked {
                Some((end, tok)) => {
                    // `include`'s `>` may be missing: never past the line.
                    self.take(end, tok);
                    prev = b'a';
                }
                None => {
                    self.i += 1;
                    prev = c;
                }
            }
            // `*` and `&` stand between a type and a name: `char *name(`.
            after_name &= matches!(c, b'*' | b'&' | b'>' | b']') && marked.is_none();
            (after_keyword, names) = (false, None);
        }
    }

    /// Where a string with letters before its quote at `i` ends, if it is one.
    fn prefixed(&self, i: usize, g: &Grammar, rust: bool) -> Option<usize> {
        if rust {
            let quote = self.until(i, |c| c != b'#');
            let hashes = quote - i;
            let raw = self.at(i - 1) == b'r';
            if raw && self.at(quote) == b'"' {
                // The first quote with as many hashes after it.
                let mut j = quote + 1;
                loop {
                    j = self.after(j, "\"");
                    let n = self.b[j..].iter().take(hashes).take_while(|&&c| c == b'#').count();
                    if n == hashes || j >= self.b.len() {
                        return Some(j + n);
                    }
                }
            }
            if hashes > 0 {
                return None;
            }
            if self.at(i) == b'\'' && self.at(i - 1) != b'b' {
                return None;
            }
        }
        if rust && self.at(i) == b'\'' {
            return Some(self.string_end(i + 1, &Quote { open: "'", close: "'", escape: Escape::Backslash, lines: false }));
        }
        let q = g.strings.iter().find(|q| self.starts(i, q.open))?;
        Some(self.string_end(i + q.open.len(), q))
    }

    /// Where the pattern whose text starts at `i` ends, with its flags, if it
    /// closes on its line.
    fn pattern_end(&self, i: usize) -> Option<usize> {
        let mut set = false;
        let mut j = i;
        loop {
            match self.at(j) {
                0 | b'\n' => return None,
                b'\\' => j += 1,
                b'[' => set = true,
                b']' => set = false,
                b'/' if !set => return (j > i).then(|| self.until(j + 1, |c| !c.is_ascii_alphabetic())),
                _ => {}
            }
            j += 1;
        }
    }

    /// Command lines. In a terminal session only the lines after a prompt
    /// are commands; the rest is what they printed.
    fn shell(&mut self, session: bool) {
        /// After these, another command follows.
        const BEFORE_COMMAND: &[&str] = &["!", "command", "do", "doas", "elif", "else", "env", "exec", "if", "nohup", "sudo", "then", "time", "until", "while", "xargs", "{"];
        const KEYWORDS: &[&str] = &["case", "coproc", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in", "select", "then", "until", "while"];
        let mut command = true;
        let mut line_start = true;
        let mut heredoc: Option<Range<usize>> = None;
        while self.i < self.b.len() {
            let i = self.i;
            let c = self.b[i];
            if std::mem::take(&mut line_start) {
                let at = self.skip_blanks(i);
                let mark = self.at(at);
                let prompt = matches!(mark, b'$' | b'%' | b'>' | b'#') && self.at(at + 1) == b' ' && (session || mark == b'$');
                if prompt {
                    self.i = at;
                    self.take(at + 1, Tok::Comment);
                    command = true;
                    continue;
                } else if session {
                    // Kept plain, and the next line looked at afresh.
                    self.i = (self.eol(i) + 1).min(self.b.len());
                    line_start = true;
                    continue;
                }
            }
            let word_start = i == 0 || is_space(self.b[i - 1]) || matches!(self.b[i - 1], b';' | b'(' | b')' | b'|' | b'&' | b'`');
            match c {
                b'\n' => {
                    self.i += 1;
                    (command, line_start) = (true, true);
                    if let Some(mark) = heredoc.take() {
                        self.take(self.heredoc_end(self.i, mark), Tok::String);
                    }
                }
                b' ' | b'\t' | b'\r' => self.i += 1,
                b'#' if word_start => self.take(self.eol(i), Tok::Comment),
                b'\'' => {
                    self.take(self.after(i + 1, "'"), Tok::String);
                    command = false;
                }
                b'"' => {
                    self.quoted(b'"');
                    command = false;
                }
                b'$' if self.at(i + 1) == b'(' => {
                    self.i += 2;
                    command = true;
                }
                b'$' => {
                    self.variable();
                    command = false;
                }
                b'<' if self.starts(i, "<<") && !self.starts(i, "<<<") => {
                    let start = self.until(i + 2, |c| !matches!(c, b' ' | b'\t' | b'-' | b'\'' | b'"' | b'\\'));
                    let end = self.until(start, |c| !is_name(c));
                    if end > start {
                        heredoc = Some(start..end);
                    }
                    self.i = end.max(i + 2);
                }
                b'|' | b'&' | b';' | b'(' | b'`' => {
                    // `2>&1` and `>&2` don't start a command.
                    command = !(c == b'&' && i > 0 && matches!(self.b[i - 1], b'>' | b'<'));
                    self.i += 1;
                }
                b')' | b'<' | b'>' => self.i += 1,
                b'\\' => {
                    self.i = (i + 2).min(self.b.len());
                    // A line that goes on isn't a new command.
                    while !self.s.is_char_boundary(self.i) {
                        self.i += 1;
                    }
                }
                _ => {
                    let end = self.until(i, |c| is_space(c) || matches!(c, b'|' | b'&' | b';' | b'(' | b')' | b'<' | b'>' | b'"' | b'\'' | b'$' | b'`' | b'\\'));
                    let word = self.text(i..end);
                    let assigned = word.find('=').filter(|&n| n > 0 && self.b[i] != b'-' && word[..n].bytes().all(|c| is_name(c) || matches!(c, b'+' | b'[' | b']')));
                    if let (true, Some(n)) = (command, assigned) {
                        self.take(i + n, Tok::Type);
                        self.i = end;
                        // `A=1 command`: a value touching the name isn't one.
                        continue;
                    }
                    let keyword = KEYWORDS.contains(&word) && (command || word == "in" || word == "do");
                    let tok = if keyword {
                        Some(Tok::Keyword)
                    } else if command && word_start {
                        (!matches!(word, "{" | "}" | "[" | "[[" | "!" | ":")).then_some(Tok::Function)
                    } else if word_start && c == b'-' && end > i + 1 || word.bytes().all(|c| c.is_ascii_digit()) {
                        Some(Tok::Number)
                    } else {
                        None
                    };
                    command = command && BEFORE_COMMAND.contains(&word);
                    match tok {
                        Some(tok) => self.take(end, tok),
                        None => self.i = end.max(i + 1),
                    }
                }
            }
        }
    }

    /// Where the text of `<<MARK` that starts at `i` ends: at the line that
    /// is the mark, or with the code.
    fn heredoc_end(&self, i: usize, mark: Range<usize>) -> usize {
        let mut at = i;
        while at < self.b.len() {
            let end = self.eol(at);
            if self.text(at..end).trim() == self.text(mark.clone()) {
                return end;
            }
            at = end + 1;
        }
        self.b.len()
    }

    /// A string in double quotes, with the variables in it.
    fn quoted(&mut self, close: u8) {
        let mut from = self.i;
        self.i += 1;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c == b'\\' {
                self.i = (self.i + 2).min(self.b.len());
            } else if c == close {
                self.i += 1;
                break;
            } else if c == b'$' && (is_name(self.at(self.i + 1)) || self.at(self.i + 1) == b'{') {
                self.push(from..self.i, Tok::String);
                self.variable();
                from = self.i;
            } else {
                self.i += 1;
            }
        }
        // An escape may have stepped into a character.
        while !self.s.is_char_boundary(self.i) {
            self.i += 1;
        }
        self.push(from..self.i, Tok::String);
    }

    /// `$name`, `${name}` or `$1`.
    fn variable(&mut self) {
        let i = self.i;
        let end = match self.at(i + 1) {
            b'{' => self.until(i + 2, |c| matches!(c, b'}' | b'\n')) + 1,
            c if c.is_ascii_digit() || matches!(c, b'@' | b'*' | b'#' | b'?' | b'$' | b'!' | b'-') => i + 2,
            _ => self.until(i + 1, |c| !is_name(c)),
        };
        // A lone `$` stays plain.
        if end > i + 1 {
            self.take(end, Tok::Type);
        } else {
            self.i += 1;
        }
    }

    fn markup(&mut self) {
        while self.i < self.b.len() {
            let i = self.i;
            match self.b[i] {
                b'<' if self.starts(i, "<!--") => self.take(self.after(i + 4, "-->"), Tok::Comment),
                b'<' if self.starts(i, "<![CDATA[") => self.take(self.after(i + 9, "]]>"), Tok::String),
                b'<' if matches!(self.at(i + 1), b'!' | b'?') => self.take(self.after(i + 1, ">"), Tok::Comment),
                b'<' if starts_name(self.at(i + 1)) || self.at(i + 1) == b'/' => {
                    let closing = self.at(i + 1) == b'/';
                    let name = i + 1 + usize::from(closing);
                    let end = self.until(name, |c| !(is_name(c) || matches!(c, b'-' | b':' | b'.')));
                    self.i = name;
                    self.take(end, Tok::Keyword);
                    let inside = match self.text(name..end).to_ascii_lowercase().as_str() {
                        "script" if !closing => Some(("</script", "javascript")),
                        "style" if !closing => Some(("</style", "css")),
                        _ => None,
                    };
                    self.attributes();
                    // What `/>` closed has nothing in it.
                    let empty = self.i >= 2 && self.b[self.i - 2] == b'/';
                    if let Some((close, language)) = inside.filter(|_| !empty) {
                        self.embedded(close, language);
                    }
                }
                b'&' => {
                    let end = self.until(i + 1, |c| !(c.is_ascii_alphanumeric() || c == b'#'));
                    if self.at(end) == b';' && end > i + 1 {
                        self.take(end + 1, Tok::Number);
                    } else {
                        self.i += 1;
                    }
                }
                _ => self.i = self.until(i + 1, |c| matches!(c, b'<' | b'&')),
            }
        }
    }

    /// A tag's attributes, up to and with its `>`.
    fn attributes(&mut self) {
        let mut value = false;
        while self.i < self.b.len() {
            let i = self.i;
            match self.b[i] {
                b'>' => {
                    self.i += 1;
                    return;
                }
                // A tag that was never closed: the next one starts.
                b'<' => return,
                q @ (b'"' | b'\'') => {
                    self.take(self.after(i + 1, if q == b'"' { "\"" } else { "'" }), Tok::String);
                    value = false;
                }
                b'=' => {
                    value = true;
                    self.i += 1;
                }
                c if is_space(c) || c == b'/' => self.i += 1,
                _ => {
                    let end = self.until(i + 1, |c| is_space(c) || matches!(c, b'=' | b'>' | b'<' | b'/' | b'"' | b'\'')).max(i + 1);
                    self.take(end, if std::mem::take(&mut value) { Tok::String } else { Tok::Function });
                }
            }
        }
    }

    /// Code in another language, up to the tag that ends it.
    fn embedded(&mut self, close: &str, language: &str) {
        let start = self.i;
        let mut end = start;
        // In any case: `</SCRIPT>` ends it too.
        while end < self.b.len() && !self.b[end..].get(..close.len()).is_some_and(|b| b.eq_ignore_ascii_case(close.as_bytes())) {
            end = self.until(end + 1, |c| c == b'<');
        }
        let Some(language) = find(language) else { return };
        let mut inner = Lex { s: self.s, b: &self.b[..end], i: start, out: std::mem::take(&mut self.out) };
        match &language.lexer {
            Lexer::Words(g) => inner.words(g, words_of(language, g)),
            _ => inner.css(),
        }
        self.out = inner.out;
        self.i = end;
    }

    fn css(&mut self) {
        // Whether what is read now is a value (`color: here`), and where the
        // rule or declaration read now ends.
        let mut value = false;
        let mut part = 0;
        let mut selector = true;
        while self.i < self.b.len() {
            let i = self.i;
            let c = self.b[i];
            if is_space(c) {
                self.i += 1;
                continue;
            }
            if self.starts(i, "/*") {
                self.take(self.after(i + 2, "*/"), Tok::Comment);
                continue;
            }
            // Sass has line comments; `//` in a URL isn't one.
            if self.starts(i, "//") && (i == 0 || is_space(self.b[i - 1])) {
                self.take(self.eol(i), Tok::Comment);
                continue;
            }
            if i >= part {
                // A rule's selector ends with `{`, a declaration with `;`.
                part = self.until(i, |c| matches!(c, b';' | b'{' | b'}')) + 1;
                selector = self.at(part - 1) == b'{';
                value = false;
            }
            match c {
                b'"' | b'\'' => {
                    let mark = if c == b'"' { "\"" } else { "'" };
                    self.take(self.string_end(i + 1, &Quote { open: mark, close: mark, escape: Escape::Backslash, lines: false }), Tok::String);
                    part = part.max(self.i);
                }
                b'@' => {
                    self.take(self.until(i + 1, |c| !(is_name(c) || c == b'-')).max(i + 1), Tok::Keyword);
                    value = true;
                }
                b'$' => self.take(self.until(i + 1, |c| !(is_name(c) || c == b'-')).max(i + 1), Tok::Type),
                b'#' | b'.' if selector && !value => self.take(self.until(i + 1, |c| !(is_name(c) || c == b'-')).max(i + 1), Tok::Type),
                b'#' => self.take(self.until(i + 1, |c| !c.is_ascii_hexdigit()).max(i + 1), Tok::Number),
                b':' => {
                    self.i += 1;
                    if selector && !value {
                        let from = self.until(i, |c| c != b':');
                        self.i = from;
                        self.take(self.until(from, |c| !(is_name(c) || c == b'-')), Tok::Function);
                    } else {
                        value = true;
                    }
                }
                b'!' => self.take(self.until(i + 1, |c| !is_name(c)).max(i + 1), Tok::Keyword),
                _ if c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'+') && self.at(i + 1).is_ascii_digit() => {
                    let end = self.number_end(if c.is_ascii_digit() { i } else { i + 1 }, false);
                    self.take(end + usize::from(self.at(end) == b'%'), Tok::Number);
                }
                _ if starts_name(c) || c == b'-' => {
                    let end = self.until(i + 1, |c| !(is_name(c) || c == b'-')).max(i + 1);
                    let tok = if self.starts(i, "--") {
                        Some(Tok::Type)
                    } else if self.at(end) == b'(' {
                        Some(Tok::Function)
                    } else if value {
                        None
                    } else if selector {
                        Some(Tok::Keyword)
                    } else {
                        Some(Tok::Function)
                    };
                    match tok {
                        Some(tok) => self.take(end, tok),
                        None => self.i = end,
                    }
                }
                _ => self.i += 1,
            }
        }
    }

    /// A value in a data file, up to `end`: strings, numbers and named values.
    fn values(&mut self, end: usize, long: bool) {
        while self.i < end.min(self.b.len()) {
            let i = self.i;
            let c = self.b[i];
            match c {
                b'#' if i == 0 || is_space(self.b[i - 1]) => self.take(self.eol(i), Tok::Comment),
                b'"' | b'\'' => {
                    let (mark, triple) = if c == b'"' { ("\"", "\"\"\"") } else { ("'", "'''") };
                    let escape = if c == b'"' { Escape::Backslash } else { Escape::Never };
                    let q = if long && self.starts(i, triple) {
                        Quote { open: triple, close: triple, escape, lines: true }
                    } else {
                        Quote { open: mark, close: mark, escape, lines: false }
                    };
                    self.take(self.string_end(i + q.open.len(), &q), Tok::String);
                }
                b'&' | b'*' | b'!' if is_name(self.at(i + 1)) || self.at(i + 1) == b'!' => {
                    self.take(self.until(i + 1, |c| is_space(c) || matches!(c, b',' | b']' | b'}')), Tok::Type);
                }
                b'$' if self.at(i + 1) == b'{' => self.variable(),
                _ if is_space(c) || matches!(c, b',' | b'[' | b']' | b'{' | b'}' | b'=') => self.i += 1,
                _ => {
                    let to = self.until(i, |c| is_space(c) || matches!(c, b',' | b'[' | b']' | b'{' | b'}')).max(i + 1);
                    let word = self.text(i..to);
                    let digits = word.trim_start_matches(['+', '-', '.']);
                    let named = matches!(word, "true" | "false" | "null" | "True" | "False" | "yes" | "no" | "on" | "off" | "~" | "inf" | "nan");
                    // A number, date, time or size; not a word with digits.
                    let number = digits.starts_with(|c: char| c.is_ascii_digit())
                        && word.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b':' | b'-' | b'+' | b'_' | b'%'))
                        && word.bytes().filter(u8::is_ascii_alphabetic).count() <= 4;
                    if named || number {
                        self.take(to, Tok::Number);
                    } else {
                        self.i = to;
                    }
                }
            }
        }
    }

    fn yaml(&mut self) {
        // Lines indented further than this are the text of a `|` or `>`.
        let mut text_in: Option<usize> = None;
        while self.i < self.b.len() {
            let start = self.i;
            let end = self.eol(start);
            let at = self.skip_blanks(start);
            let indent = at - start;
            let blank = at >= end || self.at(at) == b'\r';
            if let Some(outer) = text_in {
                if blank || indent > outer {
                    self.i = at.min(end);
                    self.take(end, Tok::String);
                    self.i = (end + 1).min(self.b.len());
                    continue;
                }
                text_in = None;
            }
            self.i = at;
            if self.starts(at, "---") || self.starts(at, "...") {
                self.take(at + 3, Tok::Comment);
            }
            // Any number of `- ` before a key.
            while self.at(self.i) == b'-' && matches!(self.at(self.i + 1), b' ' | b'\t') {
                self.i = self.skip_blanks(self.i + 1);
            }
            let key = self.i - start;
            if self.at(self.i) != b'#' {
                if let Some(colon) = self.key_end(self.i, end) {
                    self.take(colon, Tok::Function);
                    self.i += 1;
                }
            }
            let value = self.skip_blanks(self.i);
            let mark = self.text(value..end).trim_end();
            if mark.starts_with(['|', '>']) && mark.bytes().skip(1).take_while(|c| *c != b'#').all(|c| matches!(c, b'-' | b'+' | b' ') || c.is_ascii_digit()) {
                text_in = Some(key);
                self.i = value + 1;
            }
            self.values(end, false);
            self.i = self.i.max((end + 1).min(self.b.len()));
        }
    }

    /// Where the key that starts at `i` ends, if this is one: at a colon with
    /// a space or the line's end after it.
    fn key_end(&self, i: usize, end: usize) -> Option<usize> {
        let mut j = i;
        if matches!(self.at(i), b'"' | b'\'') {
            j = self.after(i + 1, if self.at(i) == b'"' { "\"" } else { "'" });
        }
        while j < end {
            match self.b[j] {
                b':' if j > i && (j + 1 >= end || is_space(self.b[j + 1])) => return Some(j),
                b'#' if j > i && is_space(self.b[j - 1]) => return None,
                b'{' | b'[' if j == i => return None,
                _ => j += 1,
            }
        }
        None
    }

    fn config(&mut self) {
        while self.i < self.b.len() {
            let at = self.skip_blanks(self.i);
            let end = self.eol(at);
            self.i = at;
            match self.at(at) {
                b'#' | b';' | b'!' => self.take(end, Tok::Comment),
                b'[' => {
                    // A section, or a line of a longer list.
                    let close = self.until(at, |c| matches!(c, b']' | b'\n'));
                    let close = self.until(close, |c| c != b']');
                    if self.text(close..end).trim_start().starts_with([',', ']']) {
                        self.values(end, true);
                    } else {
                        self.take(close.min(end), Tok::Type);
                        self.values(end, true);
                    }
                }
                _ => {
                    let equals = self.until(at, |c| matches!(c, b'=' | b':' | b'\n' | b'[' | b'{'));
                    if equals < end && matches!(self.b[equals], b'=' | b':') && !matches!(self.at(at), b'"' if self.after(at + 1, "\"") > equals) {
                        let key = self.text(at..equals).trim_end().len();
                        self.take(at + key, Tok::Function);
                        self.i = equals + 1;
                    } else if self.at(at) == b'"' && self.at(self.skip_blanks(self.after(at + 1, "\""))) == b'=' {
                        self.take(self.after(at + 1, "\""), Tok::Function);
                        self.i = self.skip_blanks(self.i) + 1;
                    }
                    self.values(end, true);
                }
            }
            // A string may have gone on over this line's end.
            let end = self.eol(self.i);
            self.values(end, true);
            self.i = self.i.max((self.eol(self.i) + 1).min(self.b.len()));
        }
    }

    fn markdown(&mut self) {
        let mut fence = super::markdown::Fences::default();
        while self.i < self.b.len() {
            let start = self.i;
            let end = self.eol(start);
            let at = self.skip_blanks(start);
            let line = self.text(start..end);
            let was_open = !fence.is_none();
            if super::markdown::fenced_line(line, &mut fence) {
                if !was_open || fence.is_none() {
                    self.take(end, Tok::Comment);
                } else {
                    self.take(end, Tok::String);
                }
            } else {
                let marks = self.until(at, |c| c != b'#');
                let digits = self.until(at, |c| !c.is_ascii_digit());
                self.i = at;
                match self.at(at) {
                    b'#' if marks - at <= 6 && matches!(self.at(marks), b' ' | b'\t') => self.take(end, Tok::Keyword),
                    b'>' => self.take(at + 1, Tok::Comment),
                    b'-' | b'*' | b'+' if self.at(at + 1) == b' ' => self.take(at + 1, Tok::Number),
                    c if c.is_ascii_digit() && matches!(self.at(digits), b'.' | b')') && self.at(digits + 1) == b' ' => self.take(digits + 1, Tok::Number),
                    _ => {}
                }
                while self.i < end {
                    let i = self.i;
                    match self.b[i] {
                        b'`' => {
                            let close = self.until(i + 1, |c| matches!(c, b'`' | b'\n'));
                            if self.at(close) == b'`' { self.take(close + 1, Tok::String) } else { self.i += 1 }
                        }
                        b']' if self.at(i + 1) == b'(' => {
                            self.i += 2;
                            self.take(self.until(i + 2, |c| matches!(c, b')' | b'\n')), Tok::Function);
                        }
                        _ => self.i = self.until(i + 1, |c| matches!(c, b'`' | b']' | b'\n')),
                    }
                }
            }
            self.i = (end + 1).min(self.b.len());
        }
    }

    fn diff(&mut self) {
        while self.i < self.b.len() {
            let end = self.eol(self.i);
            let tok = match self.b[self.i] {
                _ if ["+++", "---", "diff ", "index ", "Index: ", "==="].iter().any(|m| self.starts(self.i, m)) => Some(Tok::Comment),
                b'@' => Some(Tok::Function),
                b'+' | b'>' => Some(Tok::Added),
                b'-' | b'<' => Some(Tok::Removed),
                _ => None,
            };
            if let Some(tok) = tok {
                self.take(end, tok);
            }
            self.i = (end + 1).min(self.b.len());
        }
    }

    fn latex(&mut self) {
        while self.i < self.b.len() {
            let i = self.i;
            match self.b[i] {
                b'%' => self.take(self.eol(i), Tok::Comment),
                b'\\' => {
                    let end = self.until(i + 1, |c| !c.is_ascii_alphabetic());
                    if end == i + 1 {
                        // `\%`, `\\`.
                        self.i = (i + 2).min(self.b.len());
                        while !self.s.is_char_boundary(self.i) {
                            self.i += 1;
                        }
                        continue;
                    }
                    let environment = matches!(self.text(i + 1..end), "begin" | "end");
                    self.take(end, Tok::Keyword);
                    if environment && self.at(end) == b'{' {
                        self.i += 1;
                        self.take(self.until(end + 1, |c| matches!(c, b'}' | b'\n')), Tok::Type);
                    }
                }
                // BibTeX's `@article`.
                b'@' => self.take(self.until(i + 1, |c| !is_name(c)).max(i + 1), Tok::Function),
                b'$' => {
                    self.take(i + 1 + usize::from(self.at(i + 1) == b'$'), Tok::String);
                }
                c if c.is_ascii_digit() => self.take(self.number_end(i, false), Tok::Number),
                c if is_name(c) => self.i = self.until(i, |c| !is_name(c)),
                _ => self.i += 1,
            }
        }
    }

    fn make(&mut self) {
        const DIRECTIVES: &[&str] = &["define", "else", "endef", "endif", "export", "ifdef", "ifeq", "ifndef", "ifneq", "include", "override", "unexport", "vpath"];
        while self.i < self.b.len() {
            let start = self.i;
            let end = self.eol(start);
            let recipe = self.b[start] == b'\t';
            self.i = self.skip_blanks(start);
            if !recipe {
                let at = self.i;
                let word = self.until(at, |c| !(is_name(c) || matches!(c, b'-' | b'.' | b'/' | b'%')));
                if DIRECTIVES.contains(&self.text(at..word)) {
                    self.take(word, Tok::Keyword);
                } else {
                    // `target: needs` or `NAME := value`.
                    let mark = self.until(at, |c| matches!(c, b':' | b'=' | b'#' | b'\n' | b'$'));
                    let name = self.text(at..mark).trim_end_matches([' ', '\t', '?', '+', '!']).len();
                    if mark < end && matches!(self.b[mark], b':' | b'=') {
                        let assigned = self.b[mark] == b'=' || self.at(mark + 1) == b'=' || self.starts(mark, "::=");
                        self.take(at + name, if assigned { Tok::Type } else { Tok::Function });
                    }
                }
            }
            while self.i < end {
                let i = self.i;
                match self.b[i] {
                    b'#' if i == 0 || self.b[i - 1] != b'\\' => self.take(end, Tok::Comment),
                    b'"' | b'\'' => {
                        let close = self.b[i];
                        self.take(self.until(i + 1, |c| c == close || c == b'\n') + 1, Tok::String);
                        self.i = self.i.min(end.max(i + 1));
                    }
                    b'$' => {
                        let to = match self.at(i + 1) {
                            open @ (b'(' | b'{') => self.until(i + 2, |c| c == if open == b'(' { b')' } else { b'}' } || c == b'\n') + 1,
                            c if c.is_ascii_graphic() => i + 2,
                            _ => i + 1,
                        };
                        self.take(to.min(end), Tok::Type);
                    }
                    _ => self.i = self.until(i + 1, |c| matches!(c, b'#' | b'"' | b'\'' | b'$' | b'\n')),
                }
            }
            self.i = (end + 1).min(self.b.len());
        }
    }

    fn docker(&mut self) {
        const STEPS: &[&str] = &[
            "add", "arg", "cmd", "copy", "entrypoint", "env", "expose", "from", "healthcheck", "label", "maintainer", "onbuild", "run", "shell", "stopsignal", "user", "volume", "workdir",
        ];
        let mut continued = false;
        while self.i < self.b.len() {
            let end = self.eol(self.i);
            self.i = self.skip_blanks(self.i);
            let word = self.until(self.i, |c| !c.is_ascii_alphabetic());
            if !continued && STEPS.contains(&self.text(self.i..word).to_ascii_lowercase().as_str()) {
                self.take(word, Tok::Keyword);
            }
            continued = self.text(self.i..end).trim_end().ends_with('\\');
            while self.i < end {
                let i = self.i;
                let word_start = i == 0 || is_space(self.b[i - 1]);
                match self.b[i] {
                    b'#' if word_start => self.take(end, Tok::Comment),
                    b'"' => {
                        self.take(self.string_end(i + 1, &Quote { open: "\"", close: "\"", escape: Escape::Backslash, lines: false }), Tok::String);
                    }
                    b'\'' => self.take(self.until(i + 1, |c| matches!(c, b'\'' | b'\n')) + 1, Tok::String),
                    b'$' => self.variable(),
                    b'-' if word_start => self.take(self.until(i, |c| is_space(c) || c == b'='), Tok::Number),
                    c if c.is_ascii_digit() && word_start => self.take(self.until(i, |c| !(c.is_ascii_digit() || matches!(c, b'.' | b':'))), Tok::Number),
                    b'A' | b'a' if word_start && self.b[i..].get(..3).is_some_and(|w| w.eq_ignore_ascii_case(b"as ")) => self.take(i + 2, Tok::Keyword),
                    _ => self.i += 1,
                }
            }
            self.i = self.i.max((self.eol(self.i.min(end)) + 1).min(self.b.len()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colours(language: &str, code: &str) -> Vec<(String, Tok)> {
        let language = find(language).expect("a language");
        check(language, code);
        spans(language, code).into_iter().map(|(r, t)| (code[r].to_owned(), t)).collect()
    }

    /// What every reader promises, whatever the code.
    fn check(language: &Language, code: &str) {
        let mut end = 0;
        for (r, _) in spans(language, code) {
            assert!(r.start >= end && r.start < r.end && r.end <= code.len(), "{}: {r:?} after {end} in {code:?}", language.id);
            assert!(code.is_char_boundary(r.start) && code.is_char_boundary(r.end), "{}: {r:?} splits a character in {code:?}", language.id);
            end = r.end;
        }
    }

    /// The parts of `code` coloured as `tok`.
    fn only(language: &str, code: &str, tok: Tok) -> Vec<String> {
        colours(language, code).into_iter().filter(|(_, t)| *t == tok).map(|(s, _)| s).collect()
    }

    #[test]
    fn languages_are_listed_by_name() {
        assert!(LANGUAGES.is_sorted_by_key(|l| l.name.to_lowercase().replace('+', "")), "{:?}", LANGUAGES.iter().map(|l| l.name).collect::<Vec<_>>());
    }

    #[test]
    fn names_lead_to_languages() {
        for (name, id) in [("python", "python"), ("PY", "python"), ("c++", "cpp"), ("C#", "csharp"), ("js", "javascript"), ("sh", "bash"), ("yml", "yaml")] {
            assert_eq!(find(name).map(|l| l.id), Some(id), "{name}");
        }
        for name in ["", "text", "mermaid", "no such language"] {
            assert!(find(name).is_none(), "{name}");
        }
        // No name leads to two languages, and each is lowercase.
        let mut seen = HashMap::new();
        for l in all() {
            for name in std::iter::once(&l.id).chain(l.names) {
                assert_eq!(*name, name.to_lowercase(), "{}", l.id);
                assert!(name.len() <= NAME_CHARS);
                assert_eq!(seen.insert(*name, l.id), None, "{name} is two languages");
            }
        }
    }

    #[test]
    fn info_strings_keep_what_else_they_say() {
        for (info, name) in [
            ("python", "python"),
            ("  rust,ignore", "rust"),
            ("js title=\"a b\"", "js"),
            ("{.python .numberLines}", "python"),
            ("{r, echo=FALSE}", "r"),
            ("go{1,3}", "go"),
            ("", ""),
        ] {
            assert_eq!(named(info), name, "{info}");
        }
        assert_eq!(renamed("python", "rust"), "rust");
        assert_eq!(renamed("python title=\"x\"", "rust"), "rust title=\"x\"");
        assert_eq!(renamed("rust,ignore", ""), "text,ignore");
        assert_eq!(renamed("rust", ""), "");
        assert_eq!(renamed("", "go"), "go");
        assert_eq!(renamed("", "my `own` lang"), "my-own-lang");
        assert_eq!(label(""), PLAIN);
        assert_eq!(label("text"), PLAIN);
        assert_eq!(label("py"), "Python");
        assert_eq!(label("mermaid"), "mermaid");
    }

    #[test]
    fn typing_finds_the_language_meant() {
        let first = |typed: &str| search(typed).first().map(|l| l.name);
        assert_eq!(first("py"), Some("Python"));
        assert_eq!(first("js"), Some("JavaScript"));
        assert_eq!(first("java"), Some("Java"));
        assert_eq!(first("c"), Some("C"));
        assert_eq!(first("c#"), Some("C#"));
        assert_eq!(first("sh"), Some("Shell"));
        assert_eq!(first("postgres"), Some("SQL"));
        assert_eq!(first("zzz"), None);
        assert_eq!(search(" ").len(), all().len());
    }

    #[test]
    fn python() {
        let code = "@cache\ndef area(r: float) -> float:\n    \"\"\"Of a circle.\"\"\"\n    return 3.14 * r ** 2  # r²\nprint(f\"{area(1.5)}\", None)\n";
        assert_eq!(only("python", code, Tok::Keyword), ["def", "return"]);
        assert_eq!(only("python", code, Tok::Function), ["@cache", "area", "print"]);
        assert_eq!(only("python", code, Tok::Type), ["float", "float"]);
        assert_eq!(only("python", code, Tok::String), ["\"\"\"Of a circle.\"\"\"", "f\"{area(1.5)}\""]);
        assert_eq!(only("python", code, Tok::Comment), ["# r²"]);
        assert_eq!(only("python", code, Tok::Number), ["3.14", "2", "None"]);
        // A name after a dot is a name.
        assert_eq!(only("python", "df.type.in_\n", Tok::Keyword), Vec::<String>::new());
        assert_eq!(only("python", "class Edge(Base):", Tok::Type), ["Edge", "Base"]);
    }

    #[test]
    fn rust() {
        let code = "#[derive(Debug)]\nstruct Point<'a> { name: &'a str, c: char }\nfn main() {\n    let r = r#\"a \"raw\" one\"#; // done\n    println!(\"{}\", 'x' as u8 + b'\\n' + 0xff_u8);\n}\n";
        assert_eq!(only("rust", code, Tok::Keyword), ["struct", "fn", "let", "as"]);
        assert_eq!(only("rust", code, Tok::Type), ["Debug", "Point", "'a", "'a", "str", "char", "u8"]);
        assert_eq!(only("rust", code, Tok::Function), ["#[derive", "main", "println!"]);
        assert_eq!(only("rust", code, Tok::String), ["r#\"a \"raw\" one\"#", "\"{}\"", "'x'", "b'\\n'"]);
        assert_eq!(only("rust", code, Tok::Comment), ["// done"]);
        assert_eq!(only("rust", code, Tok::Number), ["0xff_u8"]);
        assert_eq!(only("rust", "/* a /* b */ c */ x", Tok::Comment), ["/* a /* b */ c */"]);
        assert_eq!(only("rust", "for i in 0..10 {}", Tok::Number), ["0", "10"]);
        assert_eq!(only("rust", "'é' 'ab", Tok::String), ["'é'"]);
    }

    #[test]
    fn javascript() {
        let code = "const ok = /[/'\"]+/gi.test(name) && a / b / c;\nlet s = `line\n${x}`; // it's\n";
        assert_eq!(only("js", code, Tok::Keyword), ["const", "let"]);
        assert_eq!(only("js", code, Tok::String), ["/[/'\"]+/gi", "`line\n${x}`"]);
        assert_eq!(only("js", code, Tok::Comment), ["// it's"]);
        assert_eq!(only("js", code, Tok::Function), ["test"]);
        let code = "return <Card title=\"a\">{x}</Card>;";
        assert_eq!(only("jsx", code, Tok::Keyword), ["return", "Card", "Card"]);
        assert_eq!(only("ts", "const a: Promise<string> = f<number>(1);", Tok::Type), ["Promise", "string", "number"]);
    }

    #[test]
    fn c_family() {
        let code = "#include <stdio.h>\n  #define MAX 10\nint main(void) { char *s = \"a\\\"b\"; return 1'000 + 1.5e-3f; }";
        assert_eq!(only("c", code, Tok::Keyword), ["#include", "#define", "return"]);
        assert_eq!(only("c", code, Tok::String), ["<stdio.h>", "\"a\\\"b\""]);
        assert_eq!(only("c", code, Tok::Number), ["10", "1'000", "1.5e-3f"]);
        assert_eq!(only("c", code, Tok::Function), ["main"]);
        let code = "public class A { static void Main(string[] a) { Console.WriteLine($\"{a}\" + @\"c:\\\"); new List<int>(); } }";
        assert_eq!(only("cs", code, Tok::Function), ["Main", "WriteLine"]);
        assert_eq!(only("cs", code, Tok::String), ["$\"{a}\"", "@\"c:\\\""]);
        assert_eq!(only("cs", code, Tok::Type), ["A", "void", "string", "Console", "List", "int"]);
        assert_eq!(only("go", "func (p *Point) Add(x int) error { return nil }", Tok::Function), ["Add"]);
    }

    #[test]
    fn shell() {
        let code = "$ cargo test --locked | grep -v \"$HOME/x\" && FOO=1 sudo rm a # done\nif [ -f x ]; then echo 'it''s' ${y}; fi\n";
        assert_eq!(only("bash", code, Tok::Function), ["cargo", "grep", "sudo", "rm", "echo"]);
        assert_eq!(only("bash", code, Tok::Keyword), ["if", "then", "fi"]);
        assert_eq!(only("bash", code, Tok::Type), ["$HOME", "FOO", "${y}"]);
        assert_eq!(only("bash", code, Tok::Number), ["--locked", "-v", "-f"]);
        assert_eq!(only("bash", code, Tok::Comment), ["$", "# done"]);
        let code = "cat <<EOF > a\nif this\nEOF\nls";
        assert_eq!(only("bash", code, Tok::String), ["if this\nEOF"]);
        assert_eq!(only("bash", code, Tok::Function), ["cat", "ls"]);
        assert_eq!(only("console", "$ ls -l\ntotal 0\n$ cd x", Tok::Function), ["ls", "cd"]);
    }

    #[test]
    fn data_and_markup() {
        let code = "{\"a\": [1, -2.5, true], \"b\" : \"c: d\"}";
        assert_eq!(only("json", code, Tok::Function), ["\"a\"", "\"b\""]);
        assert_eq!(only("json", code, Tok::String), ["\"c: d\""]);
        let code = "# top\nname: \"x\" # why\non:\n  - run: |\n      echo hi: 1\n    if: true\nurl: http://a.b\nn: 12\n";
        assert_eq!(only("yaml", code, Tok::Function), ["name", "on", "run", "if", "url", "n"]);
        assert_eq!(only("yaml", code, Tok::String), ["\"x\"", "echo hi: 1"]);
        assert_eq!(only("yaml", code, Tok::Comment), ["# top", "# why"]);
        assert_eq!(only("yaml", code, Tok::Number), ["true", "12"]);
        let code = "[package]\nname = \"magnetite\" # it\n\"a b\" = 2026-12-23\nlist = [\n  \"x\",\n  [1, 2],\n]\n";
        assert_eq!(only("toml", code, Tok::Type), ["[package]"]);
        assert_eq!(only("toml", code, Tok::Function), ["name", "\"a b\"", "list"]);
        assert_eq!(only("toml", code, Tok::Number), ["2026-12-23", "1", "2"]);
        let code = "<!-- hi --><p class=\"a\" hidden>&amp; it's</p><script>let a = '<p>';</script><style>p { color: #fff }</style>";
        assert_eq!(only("html", code, Tok::Keyword), ["p", "p", "script", "let", "script", "style", "p", "style"]);
        assert_eq!(only("html", code, Tok::Function), ["class", "hidden", "color"]);
        assert_eq!(only("html", code, Tok::String), ["\"a\"", "'<p>'"]);
        assert_eq!(only("html", code, Tok::Number), ["&amp;", "#fff"]);
        let code = "a.b:hover, #c { margin: 1.5em -2px; color: var(--x) !important; }\n@media (max-width: 10px) { p { top: 0 } }";
        assert_eq!(only("css", code, Tok::Type), [".b", "#c", "--x"]);
        assert_eq!(only("css", code, Tok::Number), ["1.5em", "-2px", "10px", "0"]);
        assert_eq!(only("css", code, Tok::Function), ["hover", "margin", "color", "var", "top"]);
    }

    #[test]
    fn others() {
        assert_eq!(only("sql", "SELECT count(*) FROM t WHERE a = 'it''s' -- x", Tok::Keyword), ["SELECT", "FROM", "WHERE"]);
        assert_eq!(only("sql", "SELECT 'it''s'", Tok::String), ["'it''s'"]);
        assert_eq!(only("matlab", "y = A' * x'; s = 'text' % c", Tok::String), ["'text'"]);
        assert_eq!(only("haskell", "foldl' f 'a' xs -- c", Tok::String), ["'a'"]);
        assert_eq!(only("clojure", "(defn go! [x] (inc x)) ; c", Tok::Function), ["go!", "inc"]);
        assert_eq!(only("lua", "--[[ a\nb ]] local x = [[t]]", Tok::Comment), ["--[[ a\nb ]]"]);
        assert_eq!(only("ruby", "x.empty? ? :a : 'b'", Tok::Number), [":a"]);
        assert_eq!(only("php", "#[Pure]\n$x = $this->go(); # c", Tok::Type), ["$x", "$this"]);
        let diff = "--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n same";
        assert_eq!(only("diff", diff, Tok::Added), ["+new"]);
        assert_eq!(only("diff", diff, Tok::Removed), ["-old"]);
        assert_eq!(only("latex", "\\begin{align} 50\\% % c", Tok::Type), ["align"]);
        assert_eq!(only("latex", "\\begin{align} 50\\% % c", Tok::Comment), ["% c"]);
        assert_eq!(only("make", "all: x.o\n\tcc $(FLAGS) -o a\nFLAGS := -O2\n", Tok::Function), ["all"]);
        assert_eq!(only("make", "all: x.o\n\tcc $(FLAGS) -o a\nFLAGS := -O2\n", Tok::Type), ["$(FLAGS)", "FLAGS"]);
        assert_eq!(only("dockerfile", "FROM rust:1 AS build\nRUN cargo \\\n  run", Tok::Keyword), ["FROM", "AS", "RUN"]);
        assert_eq!(only("md", "# Hi\n`a` [b](c)\n", Tok::Keyword), ["# Hi"]);
    }

    /// Anything at all can stand in a code block: each language reads bits of
    /// every other, cut anywhere, without a panic.
    #[test]
    fn any_text_is_read_without_harm() {
        const BITS: &[&str] = &[
            "\"", "'", "`", "\"\"\"", "\\", "/*", "*/", "//", "#", "#[", "r#\"", "$", "${", "$(", "<", "</", "<!--", "<script>", "</style", "<style", ">", "{", "}", "(", ")", "[", "]", "@", "@\"",
            "é", "日本", "\u{1F600}", " ", "\n", "\r\n", "\t", "a", "fn ", "class ", "x.y", "1", "1.", ".5e-", "0x", ":", ";", "=", "- ", "|", "<<EOF", "EOF", "%", "&", "&amp;", "--", "--[[", "```", "~~~", "!", "?",
            "\0", "u8\"", "f'", "=begin", "SELECT",
        ];
        let mut seed = 7u32;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % n
        };
        for _ in 0..400 {
            let code: String = (0..random(24)).map(|_| BITS[random(BITS.len())]).collect();
            for l in all() {
                check(l, &code);
            }
        }
    }

    /// No code makes a reader look over the same part again and again.
    #[test]
    fn long_code_is_read_in_one_go() {
        let started = std::time::Instant::now();
        for bit in ["\"", "'", "/", "[/", "<", "<a ", "{", "(", "/*", "#", "<<A\n", "$", "a ", "r#\"", "\\", ":", "a:b{", "- ", "\"\"\" ", "|\n", "`", "[", "&", "=/"] {
            let code = bit.repeat(8_000 / bit.len());
            for l in all() {
                let n = spans(l, &code).len();
                assert!(n <= code.len());
            }
        }
        // Reading it all takes a few seconds even unoptimized; over and
        // over, minutes.
        assert!(started.elapsed().as_secs() < 90, "{:?}", started.elapsed());
    }
}

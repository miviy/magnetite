//! The keys, over plain lines of text.

use super::motions::Cells;
use super::*;

/// Lines of text with a view ten lines high and rows ten characters long.
#[derive(Default)]
struct Plain {
    lines: Vec<String>,
    undo: Vec<(Vec<String>, Pos)>,
    redo: Vec<(Vec<String>, Pos)>,
    grouped: Option<(Vec<String>, bool, Pos)>,
    top: usize,
    clipboard: String,
    asked: bool,
    saved: bool,
}

const ROW: usize = 10;

fn byte(line: &str, col: usize) -> usize {
    line.char_indices().nth(col).map_or(line.len(), |(i, _)| i)
}

impl Plain {
    fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// A place as a character of the whole text, and back.
    fn flat(&self, at: Pos) -> usize {
        self.lines[..at.line].iter().map(|l| l.chars().count() + 1).sum::<usize>() + at.col
    }

    fn pos(&self, mut at: usize) -> Pos {
        for (i, l) in self.lines.iter().enumerate() {
            let n = l.chars().count();
            if at <= n {
                return Pos::new(i, at);
            }
            at -= n + 1;
        }
        unreachable!()
    }

    fn splice(&mut self, a: Pos, b: Pos, new: &str) -> Pos {
        let text = self.text();
        let (a, b) = (self.flat(a), self.flat(b));
        let text = format!("{}{new}{}", &text[..byte(&text, a)], &text[byte(&text, b)..]);
        self.set(text.split('\n').map(str::to_owned).collect());
        self.pos(a + new.chars().count())
    }

    fn set(&mut self, lines: Vec<String>) {
        if lines == self.lines {
            return;
        }
        match &mut self.grouped {
            Some((_, changed, _)) => *changed = true,
            None => panic!("a change outside an undo step"),
        }
        self.lines = lines;
    }

    fn span(&self, span: Span) -> (Pos, Pos) {
        match span {
            Span::Chars(a, b) => (a, b),
            Span::Lines(a, b) => (Pos::new(a, 0), Pos::new(b, self.lines[b].chars().count())),
        }
    }
}

impl Surface for Plain {
    fn lines(&self) -> usize {
        self.lines.len()
    }
    fn line(&self, line: usize) -> Cow<'_, str> {
        self.lines[line].as_str().into()
    }
    fn goal(&self, at: Pos) -> Goal {
        Goal { row: at.col / ROW, x: (at.col % ROW) as f32 }
    }
    fn col_at(&self, line: usize, goal: Goal) -> usize {
        let n = self.lines[line].chars().count();
        if goal == Goal::END {
            n
        } else {
            (goal.row * ROW + goal.x as usize).min(n)
        }
    }
    fn next_line(&self, line: usize, _: Goal, down: bool) -> Option<usize> {
        if down {
            Some(line + 1).filter(|&l| l < self.lines.len())
        } else {
            line.checked_sub(1)
        }
    }
    fn next_row(&self, at: Pos, goal: Goal, down: bool) -> Option<Pos> {
        let rows = |line: usize| self.lines[line].chars().count().saturating_sub(1) / ROW;
        let row = at.col / ROW;
        let (line, row) = match down {
            true if row < rows(at.line) => (at.line, row + 1),
            true => (self.next_line(at.line, goal, true)?, 0),
            false if row > 0 => (at.line, row - 1),
            false => (at.line.checked_sub(1)?, rows(at.line - 1)),
        };
        Some(Pos::new(line, (row * ROW).saturating_add(goal.x as usize).min(self.lines[line].chars().count())))
    }
    fn row(&self, at: Pos) -> (usize, usize) {
        let start = at.col / ROW * ROW;
        (start, (start + ROW).min(self.lines[at.line].chars().count()))
    }
    fn in_view(&self) -> (usize, usize) {
        (self.top.min(self.lines.len() - 1), (self.top + 9).min(self.lines.len() - 1))
    }
    fn pages(&self, at: Pos, goal: Goal, pages: f32) -> Pos {
        let line = at.line.saturating_add_signed((pages * 10.0) as isize).min(self.lines.len() - 1);
        Pos::new(line, self.col_at(line, goal))
    }
    fn scroll(&mut self, by: Scroll, at: Pos) -> Option<Pos> {
        match by {
            Scroll::Pages(p) => self.top = self.top.saturating_add_signed((p * 10.0) as isize),
            Scroll::Rows(r) => self.top = self.top.saturating_add_signed(r as isize),
            Scroll::Top => self.top = at.line,
            Scroll::Middle => self.top = at.line.saturating_sub(5),
            Scroll::Bottom => self.top = at.line.saturating_sub(9),
        }
        self.top = self.top.min(self.lines.len() - 1);
        (at.line < self.top).then(|| Pos::new(self.top, 0))
    }

    fn copy(&self, span: Span) -> String {
        let text = self.text();
        let (a, b) = self.span(span);
        text[byte(&text, self.flat(a))..byte(&text, self.flat(b))].to_owned()
    }
    fn delete(&mut self, span: Span) -> Pos {
        match span {
            Span::Chars(a, b) => {
                self.splice(a, b, "");
                a
            }
            Span::Lines(a, b) => {
                let mut lines = self.lines.clone();
                lines.drain(a..=b);
                if lines.is_empty() {
                    lines.push(String::new());
                }
                self.set(lines);
                Pos::new(a.min(self.lines.len() - 1), 0)
            }
        }
    }
    fn clear(&mut self, first: usize, last: usize) -> Pos {
        let indent: String = self.lines[first].chars().take_while(|c| *c == ' ').collect();
        let (a, b) = self.span(Span::Lines(first, last));
        self.splice(a, b, &indent)
    }
    fn put(&mut self, at: Pos, text: &str) -> Pos {
        self.splice(at, at, text)
    }
    fn put_lines(&mut self, line: usize, below: bool, text: &str) -> (usize, usize) {
        let at = line + usize::from(below);
        let new: Vec<String> = text.split('\n').map(str::to_owned).collect();
        let n = new.len();
        let mut lines = self.lines.clone();
        lines.splice(at..at, new);
        self.set(lines);
        (at, at + n - 1)
    }
    fn open(&mut self, line: usize, below: bool) -> Pos {
        let (at, _) = self.put_lines(line, below, "");
        Pos::new(at, 0)
    }
    fn rewrite(&mut self, span: Span, with: &dyn Fn(&str) -> String) {
        let (a, b) = self.span(span);
        let new: Vec<String> = self.copy(span).split('\n').map(with).collect();
        self.splice(a, b, &new.join("\n"));
    }
    fn indent(&mut self, first: usize, last: usize, by: isize) {
        let mut lines = self.lines.clone();
        for line in &mut lines[first..=last] {
            if by > 0 {
                line.insert_str(0, &"  ".repeat(by as usize));
            } else {
                let n = line.len() - line.trim_start().len();
                line.drain(..n.min(2 * by.unsigned_abs()));
            }
        }
        self.set(lines);
    }
    fn join(&mut self, line: usize, times: usize, space: bool) -> Option<Pos> {
        let mut lines = self.lines.clone();
        let mut at = None;
        for _ in 0..times.min(lines.len() - 1 - line) {
            let next = lines.remove(line + 1);
            let line = &mut lines[line];
            let next = if space { next.trim_start() } else { &next };
            if space {
                line.truncate(line.trim_end().len());
            }
            at = Some(line.chars().count());
            if space && !line.is_empty() && !next.is_empty() {
                line.push(' ');
            }
            line.push_str(next);
        }
        self.set(lines);
        at.map(|at| Pos::new(line, at))
    }
    fn type_in(&mut self, at: Pos, typed: &[Typed]) -> Pos {
        let mut at = at;
        for t in typed {
            at = match t {
                Typed::Text(t) | Typed::Paste(t) | Typed::Link(t) => self.splice(at, at, t),
                Typed::Enter => self.splice(at, at, "\n"),
                Typed::Tab => self.splice(at, at, "\t"),
                Typed::Untab => at,
                Typed::Backspace => {
                    let from = self.pos(self.flat(at).saturating_sub(1));
                    self.splice(from, at, "");
                    from
                }
                Typed::Delete => {
                    let to = self.pos(self.flat(at) + 1);
                    self.splice(at, to, "");
                    at
                }
            };
        }
        at
    }

    fn group(&mut self, on: bool, at: Pos) {
        if on {
            assert!(self.grouped.is_none(), "an undo step inside another");
            self.grouped = Some((self.lines.clone(), false, at));
        } else if let Some((before, true, at)) = self.grouped.take() {
            self.undo.push((before, at));
            self.redo.clear();
        }
    }
    fn undo(&mut self) -> Option<Pos> {
        let (lines, at) = self.undo.pop()?;
        self.redo.push((std::mem::replace(&mut self.lines, lines), at));
        Some(at)
    }
    fn redo(&mut self) -> Option<Pos> {
        let (lines, at) = self.redo.pop()?;
        self.undo.push((std::mem::replace(&mut self.lines, lines), at));
        Some(at)
    }
    fn save(&mut self) {
        self.saved = true;
    }
    fn set_clipboard(&mut self, text: String) {
        self.clipboard = text;
    }
    fn ask_clipboard(&mut self) {
        self.asked = true;
    }
}

struct Rig {
    vim: Vim,
    s: Plain,
}

impl Rig {
    /// `text` with `|` before the character the cursor is on.
    fn new(text: &str) -> Self {
        Self::with(text, Config::default())
    }

    fn with(text: &str, config: Config) -> Self {
        let at = text.find('|').expect("a cursor");
        let plain = text.replacen('|', "", 1);
        let s = Plain { lines: plain.split('\n').map(str::to_owned).collect(), ..Default::default() };
        let mut vim = Vim::new(config);
        vim.cursor = s.pos(text[..at].chars().count());
        Self { vim, s }
    }

    fn key(&mut self, key: Key) {
        if self.vim.inserting() {
            let typed = match key {
                Key::Char(c) => Some(Typed::Text(c.to_string())),
                Key::Enter => Some(Typed::Enter),
                Key::Backspace => Some(Typed::Backspace),
                _ => None,
            };
            if let Some(typed) = typed {
                // As the editor does by itself.
                self.vim.cursor = self.s.type_in(self.vim.cursor, std::slice::from_ref(&typed));
                self.vim.typed(typed, 0.0);
                return;
            }
        }
        self.vim.key(key, &mut self.s);
        if std::mem::take(&mut self.s.asked) {
            let text = self.s.clipboard.clone();
            assert!(self.vim.clipboard(&text, false, &mut self.s));
        }
    }

    /// Keys as Vim writes them: `<Esc>`, `<CR>`, `<BS>`, `<C-r>`, `<lt>`.
    fn keys(&mut self, keys: &str) -> &mut Self {
        let mut rest = keys;
        while let Some(c) = rest.chars().next() {
            let named = rest.strip_prefix('<').and_then(|r| r.split_once('>')).and_then(|(name, after)| {
                let key = match name {
                    "Esc" => Key::Esc,
                    "CR" => Key::Enter,
                    "BS" => Key::Backspace,
                    "Up" => Key::Up,
                    "Down" => Key::Down,
                    "lt" => Key::Char('<'),
                    _ => Key::Ctrl(name.strip_prefix("C-")?.chars().next()?),
                };
                Some((key, after))
            });
            match named {
                Some((key, after)) => {
                    self.key(key);
                    rest = after;
                }
                None => {
                    self.key(Key::Char(c));
                    rest = &rest[c.len_utf8()..];
                }
            }
        }
        self
    }

    /// The text with `|` at the cursor.
    fn shown(&self) -> String {
        let text = self.s.text();
        let at = byte(&text, self.s.flat(self.vim.cursor));
        format!("{}|{}", &text[..at], &text[at..])
    }

    fn register(&self, name: char) -> Option<(&str, bool)> {
        self.vim.registers.iter().find(|(n, _)| *n == name).map(|(_, r)| (r.text.as_str(), r.lines))
    }
}

#[track_caller]
fn check(text: &str, keys: &str, want: &str) {
    let mut rig = Rig::new(text);
    rig.keys(keys);
    assert_eq!(rig.shown(), want, "{keys} on {text:?}");
    if !rig.vim.inserting() {
        assert!(rig.s.grouped.is_none(), "{keys} on {text:?} leaves an undo step open");
        // One undo and one redo for each step lead there and back.
        let steps = rig.s.undo.len();
        let after = rig.s.text();
        for _ in 0..steps {
            rig.s.undo();
        }
        assert_eq!(rig.s.text(), text.replacen('|', "", 1), "{keys} on {text:?} undone");
        for _ in 0..steps {
            rig.s.redo();
        }
        assert_eq!(rig.s.text(), after);
    }
}

#[test]
fn characters_and_lines() {
    check("one |two", "h", "one| two");
    check("|one", "h", "|one");
    check("on|e", "l", "on|e");
    check("|one two", "3l", "one| two");
    check("one\nt|wo", "<BS><BS>", "on|e\ntwo");
    check("on|e\ntwo", "  ", "one\nt|wo");
    check("  one |two  ", "0", "|  one two  ");
    check("  one |two  ", "^", "  |one two  ");
    check("  one |two  ", "$", "  one two | ");
    check("  one |two  ", "g_", "  one tw|o  ");
    check("|one two", "5|", "one |two");
    check("|a\nb\nc", "2$", "a\n|b\nc");
    check("|a\n  b\n  c", "<CR>", "a\n  |b\n  c");
    check("a\n  b\n  |c", "2-", "|a\n  b\n  c");
    check("a\n  b\n  c|c", "gg", "|a\n  b\n  cc");
    check("|a\n  b\n  c", "G", "a\n  b\n  |c");
    check("|a\n  b\n  c", "2G", "a\n  |b\n  c");
    check("|a\n  b\n  c", ":2<CR>", "a\n  |b\n  c");
    check("|a\n  b\n  c", ":$<CR>", "a\n  b\n  |c");
}

#[test]
fn up_and_down_keep_their_place() {
    check("one tw|o\nab\nthree four", "jj", "one two\nab\nthree |four");
    check("on|e\nlonger line\nx", "$j", "one\nlonger lin|e\nx");
    check("on|e\nlonger line\nx", "$jkj", "one\nlonger lin|e\nx");
    check("o|ne\ntwo\nthree", "9j", "one\ntwo\nt|hree");
    check("a|bcdefghijklmnop\nxyz", "gj", "abcdefghijk|lmnop\nxyz");
    check("abcdefghijk|lmnop\nxyz", "gj", "abcdefghijklmnop\nx|yz");
    check("abcdefghijk|lmnop", "g0", "abcdefghij|klmnop");
    check("abc|defghijklmnop", "g$", "abcdefghi|jklmnop");
}

#[test]
fn words() {
    check("|one, two", "w", "one|, two");
    check("|one, two", "ww", "one, |two");
    check("|one, two", "W", "one, |two");
    check("on|e\n\n  two", "w", "one\n|\n  two");
    check("on|e\n\n  two", "2w", "one\n\n  |two");
    check("on|e", "w", "on|e");
    check("|one two", "e", "on|e two");
    check("on|e two", "e", "one tw|o");
    check("on|e\n\n  two", "e", "one\n\n  tw|o");
    check("|one, two", "2E", "one, tw|o");
    check("one two| ", "e", "one two| ");
    check("one tw|o", "b", "one |two");
    check("one |two", "b", "|one two");
    check("one\n\n  |two", "b", "one\n|\n  two");
    check("one\n\n  |two", "2b", "|one\n\n  two");
    check("one.two |three", "B", "|one.two three");
    check("one t|wo", "ge", "on|e two");
    check("one\n|two", "ge", "on|e\ntwo");
    check("one. |two", "ge", "one|. two");
    check("one. |two", "gE", "one|. two");
    check("|čaj a čárka", "w", "čaj |a čárka");
    // A letter written as two characters is one step.
    check("|e\u{301}te\u{301} a", "l", "e\u{301}|te\u{301} a");
    check("|e\u{301}te\u{301} a", "e", "e\u{301}t|e\u{301} a");
    check("👩‍👩‍👧|👩‍👩‍👧x", "x", "👩‍👩‍👧|x");
}

#[test]
fn sentences_and_paragraphs() {
    check("|One. Two! (Three?) Four", ")", "One. |Two! (Three?) Four");
    check("|One. Two! (Three?) Four", "3)", "One. Two! (Three?) |Four");
    check("One. T|wo", "(", "One. |Two");
    check("One. T|wo", "2(", "|One. Two");
    check("|One\nTwo", ")", "One\n|Two");
    check("|One\n\nTwo", ")", "One\n|\nTwo");
    check("|One\n\nTwo", "2)", "One\n\n|Two");
    check("|One 1.5 a.b", ")", "One 1.5 a.|b");
    check("|a\nb\n\nc\n\nd", "}", "a\nb\n|\nc\n\nd");
    check("|a\nb\n\nc\n\nd", "2}", "a\nb\n\nc\n|\nd");
    check("|a\nb\n\nc\n\nd", "9}", "a\nb\n\nc\n\n|d");
    check("a\nb\n\nc\n\n|d", "{", "a\nb\n\nc\n|\nd");
    check("a\nb\n\nc\n\n|d", "9{", "|a\nb\n\nc\n\nd");
}

#[test]
fn finding_a_character() {
    check("|a,b,c,d", "f,", "a|,b,c,d");
    check("|a,b,c,d", "2f,", "a,b|,c,d");
    check("|a,b,c,d", "f,;", "a,b|,c,d");
    check("|a,b,c,d", "f,;,", "a|,b,c,d");
    check("|a,b,c,d", "2t,", "a,|b,c,d");
    check("|a,bb,c,d", "t,;", "a,b|b,c,d");
    check("a,b,c,|d", "F,", "a,b,c|,d");
    check("a,b,cc|d", "T,", "a,b,|ccd");
    check("|a,b", "fx", "|a,b");
    check("|abc", "f<Esc>x", "|bc");
}

#[test]
fn brackets() {
    check("|f(a, (b))", "%", "f(a, (b)|)");
    check("f(a, (b)|)", "%", "f|(a, (b))");
    check("{|\n  a\n}", "0%", "{\n  a\n|}");
    check("a |b", "%", "a |b");
    check("a|\nb\nc\nd", "50%", "a\n|b\nc\nd");
}

#[test]
fn operators_over_motions() {
    check("|one two", "dw", "|two");
    check("one |two\nthree", "dw", "one| \nthree");
    check("one |two  \nthree", "dw", "one| \nthree");
    check("|one\n  two\nthree", "d2w", "|\nthree");
    check("|one two three", "2dw", "|three");
    check("|a b c d e f g", "2d3w", "|g");
    check("one t|wo three", "de", "one t| three");
    check("one two |three", "db", "one |three");
    check("one t|wo", "d0", "|wo");
    check("one |two", "D", "one| ");
    check("one |two", "d$", "one| ");
    check("on|e", "x", "o|n");
    check("on|e", "3x", "o|n");
    check("on|e", "X", "o|e");
    check("a|\n\nb", "jx", "a\n|\nb");
    check("|a(b)c", "df)", "|c");
    check("|a(b)c", "dt)", "|)c");
    check("a(b)|c", "dF(", "a|c");
    check("a|(b(c))d", "d%", "a|d");
    check("|one two one", "d/one<CR>", "|one");
    check("one\ntw|o\nthree", "dd", "one\n|three");
    check("one\ntw|o", "dd", "|one");
    check("on|e", "dd", "|");
    check("|a\nb\nc\nd", "2dd", "|c\nd");
    check("|a\nb\nc\nd", "d2d", "|c\nd");
    check("|a\nb\nc\nd", "dj", "|c\nd");
    check("a\nb\nc\n|d", "dj", "a\nb\nc\n|d");
    check("a\nb\nc\n|d", "dk", "a\n|b");
    check("a\nb\n|c\nd", "dgg", "|d");
    check("a\n|b\nc\nd", "dG", "|a");
    check("|a\nb\n\nc", "d}", "|\nc");
    check("a|a\nb\n\nc", "d}", "|a\n\nc");
    check("|a\n\nb", "d}", "|\nb");
    check("a\n\nb|b", "d{", "a\n|b");
    check("|one", "dfx", "|one");
    check("|one", "d<Esc>w", "on|e");
    check("|one two", "dy", "|one two");
}

#[test]
fn changing() {
    check("|one two", "cwx<Esc>", "|x two");
    check("on|e two", "cwx<Esc>", "on|x two");
    check("one| two", "cwx<Esc>", "one|xtwo");
    check("|one two three", "c2wx<Esc>", "|x three");
    check("|one, two", "cWx<Esc>", "|x two");
    check("one |two", "Cx<Esc>", "one |x");
    check("a\n  b|b\nc", "ccx<Esc>", "a\n  |x\nc");
    check("a\n  b|b\nc", "2Sx<Esc>", "a\n  |x");
    check("|abc", "sx<Esc>", "|xbc");
    check("|", "sx<Esc>", "|x");
    check("|", "cwx<Esc>", "|x");
    check("|", "Cx<Esc>", "|x");
    check("|(one)", "%ci(x<Esc>", "(|x)");
    check("|()", "ci(x<Esc>", "(|x)");
}

#[test]
fn inserting() {
    check("|one", "ix<Esc>", "|xone");
    check("|one", "axy<Esc>", "ox|yne");
    check("  on|e", "Ix<Esc>", "  |xone");
    check("|one", "Ax<Esc>", "one|x");
    check("|one\ntwo", "ox<Esc>", "one\n|x\ntwo");
    check("|one\ntwo", "Ox<Esc>", "|x\none\ntwo");
    check("|one", "3ihi <Esc>", "hi hi hi| one");
    check("|one", "2ox<CR>y<Esc>", "one\nx\ny\nx\n|y");
    check("|one", "20i-<Esc>", "-------------------|-one");
    check("|one", "ix<C-[>", "|xone");
}

#[test]
fn text_objects() {
    check("one t|wo three", "diw", "one | three");
    check("one t|wo three", "daw", "one |three");
    check("one t|wo", "daw", "on|e");
    check("one| two three", "daw", "one| three");
    check("one| two three", "diw", "one|two three");
    check("one t|wo three", "d2iw", "one |three");
    check("|a b c d", "d2aw", "|c d");
    check("a |b, c", "daW", "a |c");
    check("f(a, |b)", "di(", "f(|)");
    check("f(a, |b)", "da(", "|f");
    check("f(a, (|b))", "d2i(", "f(|)");
    check("f|(a)", "dib", "f(|)");
    check("a <b|c> d", "da<lt>", "a | d");
    check("{\n  o|ne\n  two\n}", "di{", "{\n|}");
    check("{\n  o|ne\n  two\n}", "ci{x<Esc>", "{\n  |x\n}");
    check("{ a\n o|ne\n b }", "diB", "{|}");
    check("say \"on|e two\" now", "di\"", "say \"|\" now");
    check("say \"on|e two\" now", "da\"", "say |now");
    check("|say \"one\" now", "ci\"x<Esc>", "say \"|x\" now");
    check("it's 'fo|o' x", "di'", "it's '|' x");
    check("a `b\\`|c` d", "di`", "a `|` d");
    check("One. T|wo two. Three", "dis", "One. | Three");
    check("One. T|wo two. Three", "das", "One. |Three");
    check("One. T|wo", "das", "One|.");
    check("a\n\nb|b\nc\n\nd", "dip", "a\n\n|\nd");
    check("a\n\nb|b\nc\n\nd", "dap", "a\n\n|d");
    check("a\n\nb|b\nc", "dap", "|a");
    check("a\n|\n\nb", "dip", "a\n|b");
    check("a\n\nb|b\nc\n\nd", "cipx<Esc>", "a\n\n|x\n\nd");
    check("a|b", "di(", "a|b");
}

#[test]
fn case_and_indent() {
    check("|one two", "gUw", "|ONE two");
    check("ONE T|WO", "guiw", "ONE |two");
    check("o|ne two", "gUU", "O|NE TWO");
    check("o|ne two", "gUgU", "O|NE TWO");
    check("O|NE\nTWO", "2guu", "o|ne\ntwo");
    check("O|ne", "g~~", "o|NE");
    check("|one", "~", "O|ne");
    check("|one", "9~", "ON|E");
    check("|a\nb", ">>", "  |a\nb");
    check("|a\nb\nc", "2>>", "  |a\n  b\nc");
    check("|a\nb\nc", ">j", "  |a\n  b\nc");
    check("    |a\nb", "<lt><lt>", "  |a\nb");
    check("|a\n\nb", ">ip", "  |a\n\nb");
}

#[test]
fn replacing_and_joining() {
    check("|one", "rx", "|xne");
    check("|one", "3rx", "xx|x");
    check("|one", "4rx", "|one");
    check("one| two", "r<CR>", "one\n|two");
    check("|one", "r<Esc>x", "|ne");
    check("o|ne\n  two", "J", "one| two");
    check("o|ne\n  two\nthree", "3J", "one two| three");
    check("o|ne\n  two", "gJ", "one|  two");
    check("on|e", "J", "on|e");
}

#[test]
fn registers() {
    check("|one two", "yww\"0P", "one one| two");
    check("|one two", "ywP", "one| one two");
    check("|one two", "ywp", "oone| ne two");
    check("|one two", "ywgP", "one |one two");
    check("o|ne\ntwo", "yyp", "one\n|one\ntwo");
    check("o|ne\ntwo", "yyP", "|one\none\ntwo");
    check("o|ne\ntwo", "yygp", "one\none\n|two");
    check("o|ne\n  two", "jyyk2p", "one\n  |two\n  two\n  two");
    check("|ab", "xp", "b|a");
    check("|ab", "ylx3P", "aa|ab");
    check("|", "ip<Esc>\"xp", "|p");
    check("|one two", "\"aywwdw\"aP", "oneone|  ");
    check("|one two", "\"_dwp", "|two");
    check("|one two\nthree", "vjy$p", "one two|one two\nt\nthree");
    let mut rig = Rig::new("|one two three");
    rig.keys("ywwdw");
    assert_eq!(rig.register('0'), Some(("one ", false)));
    assert_eq!(rig.register('"'), Some(("two ", false)));
    rig.keys("\"ayiw0\"Ayiw");
    assert_eq!(rig.register('a'), Some(("threeone", false)));
    rig.keys("\"Ayy");
    assert_eq!(rig.register('a'), Some(("threeone\none three", true)));
}

#[test]
fn the_clipboard() {
    // Its register is asked for only when it is used.
    let mut rig = Rig::new("|one two");
    rig.keys("yw");
    assert_eq!(rig.s.clipboard, "");
    rig.keys("\"+yw");
    assert_eq!(rig.s.clipboard, "one ");
    rig.s.clipboard = "six\n".into();
    rig.keys("\"*p");
    assert_eq!(rig.shown(), "one two\n|six");
    rig.keys("p");
    assert_eq!(rig.shown(), "one two\nsone| ix");
    // Shared, every yank and put goes through it.
    let mut rig = Rig::with("|one\ntwo", Config { clipboard: true, ..Default::default() });
    rig.keys("yy");
    assert_eq!(rig.s.clipboard, "one\n");
    rig.keys("p");
    assert_eq!(rig.shown(), "one\n|one\ntwo");
    rig.s.clipboard = "x\r\ny".into();
    rig.keys("P");
    assert_eq!(rig.shown(), "one\n|x\nyone\ntwo");
    rig.keys("\"_dd\"ayw\"ap");
    assert_eq!(rig.s.clipboard, "x\r\ny");
    // The system's own paste goes in like `p`, and into a search.
    let mut rig = Rig::new("|one");
    rig.vim.pasted("x", false, &mut rig.s);
    assert_eq!(rig.shown(), "o|xne");
    rig.keys("viw");
    rig.vim.pasted("y", false, &mut rig.s);
    assert_eq!(rig.shown(), "|y");
    rig.keys("0/");
    rig.vim.pasted("abc\ndef", false, &mut rig.s);
    assert_eq!(rig.vim.prompt().map(|p| p.text.as_str()), Some("abc"));
}

#[test]
fn visual_mode() {
    check("|one two", "vld", "|e two");
    check("|one two", "vwd", "|wo");
    check("one |two", "vbd", "|wo");
    check("one\nt|wo\nthree", "vkd", "o|o\nthree");
    check("o|ne\ntwo", "v$d", "o|two");
    check("o|ne\ntwo", "v$cx<Esc>", "o|x\ntwo");
    check("|\nb", "vd", "|b");
    check("a\nb|b\nc", "Vd", "a\n|c");
    check("|a\nb\nc", "Vjd", "|c");
    check("|a\nb\nc", "vjD", "|c");
    check("|a\nb\nc", "Vjcx<Esc>", "|x\nc");
    check("one |two", "viwy0P", "tw|oone two");
    check("|a b", "vU", "|A b");
    check("|ab\ncd", "Vj~", "|AB\nCD");
    check("|ab\ncd", "vjrx", "|xx\nxd");
    check("|a\nb\nc", "VjJ", "a| b\nc");
    check("|a\nb\nc", "VJ", "a| b\nc");
    check("|a\nb", "Vj>", "  |a\n  b");
    check("|a\nb", "V2>", "    |a\nb");
    check("ab|cd", "vhohd", "a|cd");
    check("a|bcd", "vlohd", "|d");
    check("a (b |c) d", "vi(d", "a (|) d");
    check("a ((b |c) e) d", "vi(i(d", "a (|) d");
    check("|aa bb cc", "viwiwiwd", "| cc");
    check("|aa bb cc", "vawawd", "|cc");
    check("|a\na\n\nb\n\nc", "vipipd", "|b\n\nc");
    check("|one two", "vl<Esc>x", "o|e two");
    check("|one two", "vlvx", "o|e two");
    check("|one two", "vl<Esc>$gvd", "|e two");
    check("|one two", "vlIx<Esc>", "|xone two");
    check("|one two", "vlAx<Esc>", "on|xe two");
    let mut rig = Rig::new("|one");
    rig.keys("V");
    assert_eq!((rig.vim.mode(), rig.vim.selection(&rig.s)), (Mode::VisualLine, Span::Lines(0, 0)));
    rig.keys("v");
    assert_eq!((rig.vim.mode(), rig.vim.selection(&rig.s)), (Mode::Visual, Span::Chars(Pos::new(0, 0), Pos::new(0, 1))));
}

#[test]
fn putting_over_a_selection() {
    check("|one two", "yiwwviwp", "one on|e");
    // What it replaced is what `p` puts next, unlike with `P`.
    check("|one two", "yiwwviwpp", "one onetw|o");
    check("|one two", "yiwwviwPp", "one oneon|e");
    check("|one\ntwo\nx", "yyjVp", "one\n|one\nx");
    check("|one\ntwo", "yyjVp", "one\n|one");
    check("|one\n", "yyVjp", "|one");
    check("|one\ntwo", "yiwjVp", "one\n|one");
    check("|one\na b c", "yyjwviwp", "one\na \n|one\n c");
    check("|ab\ncd", "xVp", "|a\ncd");
}

#[test]
fn repeating() {
    check("|a b c d", "dw.", "|c d");
    check("|a b c d", "dw2.", "|d");
    check("|a b c d", "2dwu3.", "|d");
    check("|one two three", "cwx<Esc>w.w.", "x x |x");
    check("|a\nb", "Ax<Esc>j.", "ax\nb|x");
    check("|a\nb", "ox<Esc>.", "a\nx\n|x\nb");
    check("|a", "ix<Esc>3.", "xx|xxa");
    check("|a", "3ix<Esc>.", "xxxx|xxa");
    check("|abcdef", "vld.", "|ef");
    check("|a\nb\nc\nd\ne", "Vjd.", "|e");
    check("a |b\nc d\ne", "v$cx<Esc>j0.", "a x\n|x\ne");
    check("a |b\nc d\ne\nf", "vj$cx<Esc>0.", "|x\nf");
    check("|a.b.c", "df..", "|c");
    check("|abc", "rxl.", "x|xc");
    check("|abc", "~.", "AB|c");
    check("|a\nb\nc", "J.", "a b| c");
    check("|ab", "xp.", "ba|a");
    check("|a\nb", ">>.", "    |a\nb");
    // A yank or a move isn't a change.
    check("|a b c", "dwywl.", "b|c");
    check("|one\ntwo", "ab<BS>c<Esc>j0.", "ocne\nt|cwo");
}

#[test]
fn undo_takes_back_whole_commands() {
    let mut rig = Rig::new("|one two");
    rig.keys("cwab<CR>c<Esc>");
    assert_eq!(rig.s.text(), "ab\nc two");
    rig.keys("Gu");
    assert_eq!(rig.shown(), "|one two");
    rig.keys("<C-r>");
    assert_eq!(rig.s.text(), "ab\nc two");
    rig.keys("dd.");
    assert_eq!(rig.s.text(), "");
    rig.keys("2u");
    assert_eq!(rig.s.text(), "ab\nc two");
    rig.keys("9u");
    assert_eq!(rig.s.text(), "one two");
    assert_eq!(rig.vim.message(), Some("Nothing to undo"));
}

#[test]
fn searching() {
    check("|one two one two", "/two<CR>", "one |two one two");
    check("|one two one two", "/two<CR>n", "one two one |two");
    check("|one two one two", "/two<CR>nn", "one |two one two");
    check("|one two one two", "/two<CR>N", "one two one |two");
    check("|one two one two", "?two<CR>", "one two one |two");
    check("|one two one two", "?two<CR>n", "one |two one two");
    check("|a\nTwo\ntwo", "/two<CR>", "a\n|Two\ntwo");
    check("|a\ntwo\nTwo", "/Two<CR>", "a\ntwo\n|Two");
    check("|one two one", "/tw<BS>x<BS>w<CR>", "one |two one");
    check("|one two", "/two<Esc>", "|one two");
    check("|one two", "/<BS>x", "|ne two");
    check("|one two one", "2/one<CR>", "|one two one");
    // One may start in another.
    check("|banana", "/ana<CR>", "b|anana");
    check("|banana", "/ana<CR>n", "ban|ana");
    check("ban|ana", "?ana<CR>", "b|anana");
    // Ctrl+W takes a word back, whatever the space before it.
    check("|one two", "/one\u{3000}x<C-w><C-u>two<CR>", "one |two");
    check("|one\u{3000}two", "/one\u{3000}x<C-w>two<CR>j", "|one\u{3000}two");
    check("x\n|one\u{3000}two", "?one\u{3000}x<C-w>two<CR>", "x\n|one\u{3000}two");
    check("|one oneone one", "*", "one oneone |one");
    check("|one oneone one", "g*", "one |oneone one");
    check("one oneone |one", "#", "|one oneone one");
    check("a|, b", "*", "a, |b");
    check("|one two one", "/two<CR>gg/<CR>", "one |two one");
    check("|ΣΑΣ σας", "/σας<CR>", "ΣΑΣ |σας");
    let mut rig = Rig::new("|one two");
    rig.keys("/tw");
    assert_eq!(rig.shown(), "one |two");
    assert_eq!(rig.vim.marked().map(|q| q.text.as_str()), Some("tw"));
    rig.keys("<CR>");
    assert!(rig.vim.marked().is_some());
    rig.keys("<Esc>");
    assert!(rig.vim.marked().is_none());
    rig.keys("/zz<CR>");
    assert_eq!((rig.shown().as_str(), rig.vim.message()), ("one |two", Some("Not found: zz")));
}

#[test]
fn views() {
    let text = (0..40).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    let mut rig = Rig::new(&format!("|{text}"));
    let mut at = |keys: &str| {
        rig.keys(keys);
        (rig.vim.cursor.line, rig.s.top)
    };
    assert_eq!(at("<C-d>"), (5, 5));
    assert_eq!(at("<C-f>"), (15, 15));
    assert_eq!(at("<C-u>"), (10, 10));
    assert_eq!(at("L"), (19, 10));
    assert_eq!(at("M"), (14, 10));
    assert_eq!(at("3H"), (12, 10));
    assert_eq!(at("zt"), (12, 12));
    assert_eq!(at("<C-e>"), (13, 13));
    assert_eq!(at("zb"), (13, 4));
    assert_eq!(at("2<C-y>"), (13, 2));
    assert_eq!(at("zz"), (13, 8));
}

#[test]
fn what_is_typed_and_moved_in_insert_mode() {
    // After the caret moves, `.` repeats only what was typed since.
    let mut rig = Rig::new("|one two");
    rig.keys("cwab");
    rig.vim.moved(Pos::new(0, 6), &mut rig.s);
    rig.keys("x<Esc>0.");
    assert_eq!(rig.shown(), "|xab twox");
    rig.keys("uuu");
    assert_eq!(rig.s.text(), "one two");
    // A pair of letters leaves insert mode and isn't kept.
    let mut rig = Rig::with("|one", Config { escape: Some(('j', 'k')), ..Default::default() });
    rig.keys("ia");
    assert!(!rig.vim.escapes('k', 0.1));
    rig.keys("j");
    assert!(!rig.vim.escapes('j', 0.1));
    assert!(rig.vim.escapes('k', 0.2));
    rig.vim.escape_pair(&mut rig.s);
    assert_eq!((rig.shown().as_str(), rig.vim.mode()), ("|aone", Mode::Normal));
    rig.keys(".");
    assert_eq!(rig.shown(), "|aaone");
    // Not after a while, nor when something else came between.
    rig.keys("ij");
    assert!(!rig.vim.escapes('k', 2.0));
    for between in ["x", "<CR>", "<BS>"] {
        rig.keys("j").keys(between);
        assert!(!rig.vim.escapes('k', 0.1), "{between}");
    }
}

#[test]
fn a_search_ends_in_the_text_there_is() {
    for (keys, end) in [("/x", "<Esc>"), ("/x", "<CR>"), (":2", "<Esc>"), (":", "<CR>"), ("v/x", "<BS><BS>"), ("/", "y"), ("d/", "x<CR>")] {
        let mut rig = Rig::new("one\ntwo\nthre|e");
        rig.keys(keys);
        rig.s.lines.truncate(1);
        rig.keys(end);
        assert!(rig.vim.cursor <= Pos::new(0, 2), "{keys} {end}: {:?}", rig.vim.cursor);
    }
    // The cursor going elsewhere ends it.
    let mut rig = Rig::new("one\ntwo\nthre|e");
    rig.keys("/o");
    rig.vim.moved(Pos::new(1, 1), &mut rig.s);
    assert!(rig.vim.prompt().is_none());
    rig.keys("x");
    assert_eq!(rig.shown(), "one\nt|o\nthree");
}

#[test]
fn what_isnt_covered_does_no_harm() {
    check("|one", "maqaq`a'a@a", "|one");
    check("|one", "Zg?&", "|one");
    let mut rig = Rig::new("|one");
    rig.keys(":s/a/b/<CR>");
    assert!(rig.vim.message().is_some_and(|m| m.contains(":s/a/b/")));
    rig.keys(":w<CR>");
    assert!(rig.s.saved);
    rig.keys("99999999999999999999iab<Esc>");
    assert_eq!(rig.s.text().len(), 9_999 * 2 + 3);
}

#[test]
fn the_keys_so_far_are_shown() {
    let mut rig = Rig::new("|one two");
    rig.keys("\"a2d");
    assert_eq!(rig.vim.pending(), "\"a2d");
    rig.keys("w");
    assert_eq!(rig.vim.pending(), "");
    rig.keys("3<Esc>");
    assert_eq!(rig.vim.pending(), "");
    assert!(!rig.vim.busy());
}

/// Any keys on any text: nothing panics, the cursor stays on a character, and
/// undo leads back to the start.
#[test]
fn any_keys_leave_the_text_and_cursor_whole() {
    const KEYS: &str = "hjklwbeWBEggGG0^$_ddccyy><~JxXDCsSrRpPoOiaIAvVu..;,fFtTnN*#%(){}HMLzgqm`'\"a+_23iwip9:/?-|asU ";
    const TEXTS: [&str; 6] = [
        "",
        "|",
        "one two\n\n  three (four [five] \"six\")\n\n",
        "e\u{301}te\u{301}. Šest!\n👩‍👩‍👧 x\n   \n漢字 かな",
        "{\n  a\n}\n\n\nb",
        "one line only, with ß and İ in it",
    ];
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let keys: Vec<char> = KEYS.chars().collect();
    for round in 0..600 {
        let text = TEXTS[round % TEXTS.len()];
        let config = Config { rows: random(2) == 0, clipboard: random(4) == 0, escape: None };
        let mut rig = Rig::with(&format!("|{}", text.replace('|', "")), config);
        let start = rig.s.text();
        let mut typed = String::new();
        for _ in 0..40 {
            let key = match random(12) {
                0 | 1 => Key::Esc,
                2 => [Key::Enter, Key::Backspace, Key::Tab, Key::Delete, Key::Up, Key::Down, Key::Left, Key::Right, Key::Home, Key::End, Key::PageUp, Key::PageDown][random(12)],
                3 => Key::Ctrl(['r', 'd', 'u', 'f', 'b', 'e', 'y', 'w', '['][random(9)]),
                _ => Key::Char(keys[random(keys.len())]),
            };
            typed.push_str(&format!("{key:?} "));
            rig.key(key);
            let vim = &rig.vim;
            assert!(vim.cursor.line < rig.s.lines(), "{typed} on {text:?}");
            let line = Cells::new(&rig.s.line(vim.cursor.line));
            assert_eq!(line.col(line.cell(vim.cursor.col)), vim.cursor.col, "{typed} on {text:?} parts a character");
            if vim.mode() == Mode::Normal {
                assert!(vim.cursor.col <= line.last(), "{typed} on {text:?} leaves the line");
            }
            if vim.visual() {
                vim.selection(&rig.s);
            }
            assert_eq!(rig.s.grouped.is_some(), vim.mode() == Mode::Insert, "{typed} on {text:?}");
            if rig.s.text().len() > 4_000 {
                break;
            }
        }
        rig.keys("<Esc><Esc><Esc>");
        while rig.s.undo().is_some() {}
        assert_eq!(rig.s.text(), start, "{typed}");
    }
}

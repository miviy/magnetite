//! Vim mode: what the keys mean. The engine here knows modes, counts,
//! operators, motions, text objects, registers and repeat, and nothing about
//! egui or Markdown: it reads and changes the text through [`Surface`], which
//! both editors implement (`editor/vim.rs` and `editor/formatted/vim.rs`).
//!
//! It exists only while Vim mode is on. Insert mode is the editor's own
//! typing, so shortcuts, lists and pasting work there as they always do; the
//! engine is told what was typed (to repeat it) and when it ends.

use std::borrow::Cow;

mod motions;
#[cfg(test)]
mod tests;

pub(crate) use motions::Query;
use motions::{after, cells, first_char, Object};

/// A place in the text: a line, and a character in it. The cursor is on the
/// character; as the end of a [`Span`] it is just before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub(crate) fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

/// What an operator works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Span {
    /// From one place up to another.
    Chars(Pos, Pos),
    /// Whole lines, both included.
    Lines(usize, usize),
}

impl Span {
    /// Its first and last line.
    pub(crate) fn lines(self) -> (usize, usize) {
        match self {
            Span::Chars(a, b) if b.col == 0 && b.line > a.line => (a.line, b.line - 1),
            Span::Chars(a, b) => (a.line, b.line),
            Span::Lines(a, b) => (a, b),
        }
    }
}

/// The place up and down motions keep to: a row of a wrapped line and how far
/// along it, since letters differ in width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Goal {
    pub row: usize,
    pub x: f32,
}

impl Goal {
    /// The end of every line, after `$`.
    pub(crate) const END: Goal = Goal { row: usize::MAX, x: f32::INFINITY };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Scroll {
    /// By this many views, down when positive.
    Pages(f32),
    /// By this many rows of text, down when positive.
    Rows(f32),
    /// The cursor's line to the top, middle or bottom of the view.
    Top,
    Middle,
    Bottom,
}

/// Something typed in insert mode, kept so it can be typed again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Typed {
    Text(String),
    Paste(String),
    /// A link from the suggestions, whole. In a table the bar before its label
    /// gets a backslash.
    Link(String),
    Enter,
    Tab,
    Untab,
    Backspace,
    Delete,
}

/// An editor's text, as the engine sees and changes it. Lines are what the
/// reader sees as lines (a paragraph, a list item, a line of code, a table
/// cell), without their line breaks. Every place passed in is in the text.
pub(crate) trait Surface {
    /// How many lines there are, at least one.
    fn lines(&self) -> usize;
    fn line(&self, line: usize) -> Cow<'_, str>;
    /// Whether the line parts paragraphs.
    fn blank(&self, line: usize) -> bool {
        self.line(line).trim().is_empty()
    }
    /// The text changed since it was last laid out: places on the screen are
    /// known again in the next frame.
    fn stale(&self) -> bool {
        false
    }

    fn goal(&self, at: Pos) -> Goal;
    /// The character of `line` nearest to `goal`.
    fn col_at(&self, line: usize, goal: Goal) -> usize;
    /// The line `j` or `k` goes to: in a table, the same column's cell, or
    /// coming from outside the one nearest to `goal`.
    fn next_line(&self, line: usize, goal: Goal, down: bool) -> Option<usize>;
    /// The same place one row as shown further.
    fn next_row(&self, at: Pos, goal: Goal, down: bool) -> Option<Pos>;
    /// The characters of the row as shown around `at`.
    fn row(&self, at: Pos) -> (usize, usize);
    /// The first and last line that are wholly in view.
    fn in_view(&self) -> (usize, usize);
    /// The place this many views further down.
    fn pages(&self, at: Pos, goal: Goal, pages: f32) -> Pos;
    /// Scroll; the place the cursor has to go to stay in view, if any.
    fn scroll(&mut self, by: Scroll, at: Pos) -> Option<Pos>;

    /// The lines a selection of whole ones from `first` to `last` takes in.
    fn selected(&self, first: usize, last: usize) -> (usize, usize) {
        (first, last)
    }
    /// The text of `span` as a register keeps it, lines parted by `\n`.
    fn copy(&self, span: Span) -> String;
    /// Take `span` out. Returns where its start is now.
    fn delete(&mut self, span: Span) -> Pos;
    /// Put a line break in place of `span`. Returns where the new line starts.
    fn part(&mut self, span: Span) -> Pos {
        let at = self.delete(span);
        self.type_in(at, &[Typed::Enter])
    }
    /// Empty the lines, leaving one to type in, indented as the first was.
    fn clear(&mut self, first: usize, last: usize) -> Pos;
    /// Put text in before `at`. Returns where it ends.
    fn put(&mut self, at: Pos, text: &str) -> Pos;
    /// Put whole lines below or above `line`. Returns the first and last.
    fn put_lines(&mut self, line: usize, below: bool, text: &str) -> (usize, usize);
    /// A new line to type in below or above `line`, continuing a list.
    fn open(&mut self, line: usize, below: bool) -> Pos;
    /// Rewrite the text of `span`, a line at a time.
    fn rewrite(&mut self, span: Span, with: &dyn Fn(&str) -> String);
    /// Indent the lines by this many steps, or outdent them.
    fn indent(&mut self, first: usize, last: usize, by: isize);
    /// Join the next `times` lines onto `line`, with a space where one is
    /// needed. Returns where the last one starts, `None` when none joined.
    fn join(&mut self, line: usize, times: usize, space: bool) -> Option<Pos>;
    /// Type again what was typed. Returns the caret after it.
    fn type_in(&mut self, at: Pos, typed: &[Typed]) -> Pos;

    /// Take the letter from `from` to `to` out again, which was typed last, as
    /// if it never had been.
    fn untype(&mut self, from: Pos, to: Pos) -> Pos {
        self.delete(Span::Chars(from, to))
    }

    /// Changes from here on are one step for undo, until it is called with
    /// `false`. `at` is where the cursor is then.
    fn group(&mut self, on: bool, at: Pos);
    fn undo(&mut self) -> Option<Pos>;
    fn redo(&mut self) -> Option<Pos>;

    fn save(&mut self);
    fn set_clipboard(&mut self, text: String);
    /// Ask for the clipboard's text: it arrives at [`Vim::clipboard`].
    fn ask_clipboard(&mut self);
    /// Whether the paste that comes next is to be plain text. Asked once for
    /// every paste.
    fn paste_is_plain(&mut self) -> bool {
        false
    }
    /// What another program copied, as it goes in at `at`: with the formatting
    /// it was copied with, or as the `plain` text it is.
    fn foreign(&mut self, _at: Pos, text: String, _plain: bool) -> String {
        text
    }
    /// How many more bytes the document can have.
    fn room(&self) -> usize {
        usize::MAX
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    Char(char),
    /// With Control: a small letter, or `[`.
    Ctrl(char),
    Esc,
    Enter,
    Tab,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Normal,
    Insert,
    Visual,
    VisualLine,
}

/// The settings the engine follows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Config {
    /// `j` and `k` go by rows as shown, not whole lines.
    pub rows: bool,
    /// Yanks and deletes also go to the clipboard, and `p` puts its text.
    pub clipboard: bool,
    /// Two letters that leave insert mode when typed quickly.
    pub escape: Option<(char, char)>,
}

/// Seconds between the two letters of [`Config::escape`], at most.
const ESCAPE_WITHIN: f64 = 0.5;
/// The most a count can ask for.
const MOST: usize = 9_999;
/// The most text a count may put in at once, in bytes.
const MOST_TEXT: usize = 1 << 20;
/// The most times a count types lines again.
const MOST_AGAIN: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
    Lower,
    Upper,
    Flip,
    /// The rest only ever work on a selection.
    Replace(char),
    Join(bool),
    Put { keep: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    /// Backspace and Space: on past the line's ends.
    Back,
    On,
    Up,
    Down,
    RowUp,
    RowDown,
    LineStart,
    FirstChar,
    LineEnd,
    LastChar,
    RowStart,
    RowEnd,
    Column,
    LineUp,
    LineDown,
    Word { big: bool },
    WordEnd { big: bool },
    WordBack { big: bool },
    WordEndBack { big: bool },
    Sentence { down: bool },
    Paragraph { down: bool },
    First,
    Last,
    Match,
    Find { c: char, forward: bool, till: bool },
    FindAgain { back: bool },
    ViewTop,
    ViewMiddle,
    ViewBottom,
    Pages { half: bool, down: bool },
    Again { back: bool },
    WordHere { forward: bool, whole: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Exclusive,
    Inclusive,
    Lines,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Motion(Motion),
    Object(Object, bool),
    /// The whole line, for a doubled operator.
    Lines,
    Selection(Shape),
}

/// How much a selection covered, to do the same again from elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// So many lines on, ending before this character of the last one (or,
    /// when it is all in one line, so many characters).
    Chars { lines: usize, col: usize },
    Lines(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    Here,
    After,
    FirstChar,
    LineEnd,
    Below,
    Above,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Operate(Op, Target),
    Insert(Start),
    Put { before: bool, past: bool },
    Replace(char),
    Flip,
    Join(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Command {
    count: Option<usize>,
    register: Option<char>,
    act: Act,
}

/// What the next key is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    Register,
    G,
    Z,
    Find { forward: bool, till: bool },
    Replace,
    Object { around: bool },
    /// The name after a key that isn't covered (a mark, a macro).
    Name,
}

#[derive(Clone, Debug, Default)]
struct Pending {
    register: Option<char>,
    count: Option<usize>,
    op: Option<Op>,
    /// The count typed after the operator.
    more: Option<usize>,
    wait: Option<Wait>,
    /// The keys so far, to show.
    keys: String,
}

impl Pending {
    fn total(&self) -> Option<usize> {
        match (self.count, self.more) {
            (None, None) => None,
            (a, b) => Some((a.unwrap_or(1) * b.unwrap_or(1)).min(MOST)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Register {
    text: String,
    lines: bool,
}

/// An insert that is being typed.
#[derive(Clone, Debug)]
struct Insert {
    cmd: Command,
    typed: Vec<Typed>,
    times: usize,
}

/// The line at the bottom that `/`, `?` and `:` type into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Prompt {
    pub kind: char,
    pub text: String,
    from: Pos,
    /// What a search looks for so far.
    query: Query,
}

#[derive(Debug, Default)]
pub(crate) struct Vim {
    pub config: Config,
    mode: Mode,
    /// The character the cursor is on; in insert mode, the caret.
    pub cursor: Pos,
    /// Where the selection started. Only means something in a visual mode.
    pub anchor: Pos,
    goal: Option<Goal>,
    pending: Pending,
    prompt: Option<Prompt>,
    message: Option<String>,

    insert: Option<Insert>,
    /// The last change, for `.`.
    last: Option<(Command, Vec<Typed>)>,
    /// The first letter of [`Config::escape`], and when it was typed.
    tapped: Option<f64>,

    registers: Vec<(char, Register)>,
    /// A put waiting for the clipboard's text.
    asked: Option<Command>,
    found: Option<(char, bool, bool)>,
    query: Option<Query>,
    forward: bool,
    /// Whether matches are marked in the text.
    marked: bool,
    /// The last selection, for `gv`.
    old: Option<(Mode, Pos, Pos)>,
    /// Between `q` and `q`: macros aren't covered, and the second `q` has no
    /// name after it.
    macros: bool,
}

impl Vim {
    pub(crate) fn new(config: Config) -> Self {
        Self { config, forward: true, ..Self::default() }
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    pub(crate) fn visual(&self) -> bool {
        matches!(self.mode, Mode::Visual | Mode::VisualLine)
    }

    /// Whether the editor types by itself.
    pub(crate) fn inserting(&self) -> bool {
        self.mode == Mode::Insert && self.prompt.is_none()
    }

    pub(crate) fn prompt(&self) -> Option<&Prompt> {
        self.prompt.as_ref()
    }

    pub(crate) fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// The keys of a command that isn't finished.
    pub(crate) fn pending(&self) -> &str {
        &self.pending.keys
    }

    /// Whether the next key goes on with something: Escape would drop it.
    pub(crate) fn busy(&self) -> bool {
        self.mode != Mode::Normal || self.prompt.is_some() || !self.pending.keys.is_empty()
    }

    /// The search whose matches are marked in the text.
    pub(crate) fn marked(&self) -> Option<&Query> {
        let query = match &self.prompt {
            Some(prompt) if prompt.kind != ':' => Some(&prompt.query),
            _ => self.query.as_ref().filter(|_| self.marked),
        };
        query.filter(|q| !q.text.is_empty())
    }

    /// Another note is shown: only what isn't about the text stays.
    pub(crate) fn reopened(&mut self) {
        *self = Self {
            config: std::mem::take(&mut self.config),
            registers: std::mem::take(&mut self.registers),
            query: self.query.take(),
            forward: self.forward,
            found: self.found.take(),
            last: self.last.take(),
            ..Self::default()
        };
    }

    // ---- What happens outside the engine's keys

    /// The caret moved without a key of ours (a click, an arrow key while
    /// typing, a find).
    pub(crate) fn moved(&mut self, to: Pos, s: &mut dyn Surface) {
        self.cursor = to;
        self.goal = None;
        self.tapped = None;
        self.prompt = None;
        if self.mode == Mode::Insert {
            // What was typed before is a change of its own.
            if self.insert.as_ref().is_some_and(|i| !i.typed.is_empty()) {
                self.keep_insert();
                s.group(false, to);
                s.group(true, to);
            }
            self.insert = Some(Insert { cmd: Command { count: None, register: None, act: Act::Insert(Start::Here) }, typed: Vec::new(), times: 1 });
            return;
        }
        if self.visual() {
            self.leave_visual();
        }
        self.pending = Pending::default();
        self.clamp(s);
    }

    /// Something was selected without a key of ours, from `anchor` to the
    /// character `cursor`.
    pub(crate) fn selected(&mut self, anchor: Pos, cursor: Pos) {
        if self.mode == Mode::Insert {
            return;
        }
        (self.anchor, self.cursor) = (anchor, cursor);
        self.mode = Mode::Visual;
        self.goal = None;
        self.prompt = None;
        self.pending = Pending::default();
    }

    /// So was every line, markup and all.
    pub(crate) fn selected_all(&mut self, s: &dyn Surface) {
        self.selected(Pos::new(0, 0), Pos::new(s.lines() - 1, 0));
        if self.mode == Mode::Visual {
            self.mode = Mode::VisualLine;
        }
    }

    /// The editor typed this by itself.
    pub(crate) fn typed(&mut self, typed: Typed, now: f64) {
        let first = self.config.escape.map(|(first, _)| first);
        self.tapped = matches!(&typed, Typed::Text(t) if first.is_some_and(|c| t.chars().eq([c]))).then_some(now);
        let Some(insert) = &mut self.insert else { return };
        match (insert.typed.last_mut(), typed) {
            (Some(Typed::Text(old)), Typed::Text(new)) => old.push_str(&new),
            (_, typed) => insert.typed.push(typed),
        }
    }

    /// A note was picked from the link suggestions while typing `[[`: what is
    /// typed again is the link, whole.
    pub(crate) fn picked(&mut self, link: &str) {
        self.tapped = None;
        let Some(insert) = &mut self.insert else { return };
        let opens = |t: &Typed| matches!(t, Typed::Text(t) if t.contains("[["));
        let Some(from) = insert.typed.iter().rposition(opens) else { return };
        insert.typed.truncate(from + 1);
        if let Some(Typed::Text(t)) = insert.typed.last_mut() {
            t.truncate(t.rfind("[[").unwrap_or(t.len()));
        }
        insert.typed.push(Typed::Link(format!("[[{link}]]")));
    }

    /// Whether `c`, typed now, is the second letter of the pair that leaves
    /// insert mode. The first one is in the text already.
    pub(crate) fn escapes(&self, c: char, now: f64) -> bool {
        self.config.escape.is_some_and(|(_, second)| c == second) && self.tapped.is_some_and(|at| now - at <= ESCAPE_WITHIN)
    }

    /// Leave insert mode by the pair of letters, taking the first one out.
    pub(crate) fn escape_pair(&mut self, s: &mut dyn Surface) {
        self.tapped = None;
        let c = cells(s, self.cursor.line);
        if let Some(i) = c.cell(self.cursor.col).checked_sub(1) {
            self.cursor = s.untype(Pos::new(self.cursor.line, c.col(i)), self.cursor);
        }
        if let Some(Insert { typed, .. }) = &mut self.insert {
            if let Some(Typed::Text(t)) = typed.last_mut() {
                t.pop();
                if t.is_empty() {
                    typed.pop();
                }
            }
        }
        self.leave_insert(s);
    }

    /// Whether a put waits for the clipboard's text.
    pub(crate) fn asking(&self) -> bool {
        self.asked.is_some()
    }

    /// The clipboard has no text for the put that waits.
    pub(crate) fn unanswered(&mut self) {
        if self.asked.take().is_some() {
            self.message = Some("There is no text on the clipboard".to_owned());
        }
    }

    /// The clipboard's text came, but the note had lost the keyboard.
    pub(crate) fn missed(&mut self) {
        self.asked = None;
    }

    /// The clipboard's text, asked for with [`Surface::ask_clipboard`].
    /// `false` when nothing had asked.
    pub(crate) fn clipboard(&mut self, text: &str, plain: bool, s: &mut dyn Surface) -> bool {
        let Some(cmd) = self.asked.take() else { return false };
        let text = text.replace("\r\n", "\n");
        // What was yanked here is still whole lines or not.
        let ours = self.registers.iter().map(|(_, r)| r).find(|r| clip(r) == text);
        let register = match ours {
            Some(r) => r.clone(),
            None => {
                let mut text = s.foreign(self.cursor, text, plain);
                let lines = text.ends_with('\n');
                text.truncate(text.len() - usize::from(lines));
                Register { text, lines }
            }
        };
        self.store('+', register);
        self.run(cmd, None, s);
        true
    }

    /// Text pasted by the system while the keys are ours.
    pub(crate) fn pasted(&mut self, text: &str, plain: bool, s: &mut dyn Surface) {
        if let Some(prompt) = &mut self.prompt {
            prompt.text.push_str(text.lines().next().unwrap_or_default());
            self.preview(s);
            return;
        }
        let act = if self.visual() { Act::Operate(Op::Put { keep: false }, self.selection_target(s)) } else { Act::Put { before: false, past: false } };
        let cmd = Command { count: None, register: Some('+'), act };
        self.asked = Some(cmd);
        self.clipboard(text, plain, s);
    }

    // ---- Keys

    pub(crate) fn key(&mut self, key: Key, s: &mut dyn Surface) {
        self.message = None;
        self.asked = None;
        if self.prompt.is_some() {
            return self.prompt_key(key, s);
        }
        if self.mode == Mode::Insert {
            return self.insert_key(key, s);
        }
        if let Key::Char(c) = key {
            self.pending.keys.push(c);
        }
        if matches!(key, Key::Esc | Key::Ctrl('[' | 'c')) {
            return self.escape(s);
        }
        let done = match self.pending.wait.take() {
            Some(wait) => self.waited(wait, key, s),
            None => self.fresh(key, s),
        };
        if done {
            self.pending = Pending::default();
        }
    }

    fn escape(&mut self, s: &dyn Surface) {
        let pending = self.pending.op.is_some() || self.pending.wait.is_some() || self.pending.count.is_some() || self.pending.register.is_some();
        self.pending = Pending::default();
        if pending {
            return;
        }
        if self.visual() {
            self.leave_visual();
            self.clamp(s);
        } else {
            self.marked = false;
        }
    }

    /// Whether Escape in normal mode would still do something here.
    pub(crate) fn escape_clears(&self) -> bool {
        self.marked().is_some()
    }

    /// The first key of a command, or the next one of a count or after an
    /// operator. Returns whether the command is over.
    fn fresh(&mut self, key: Key, s: &mut dyn Surface) -> bool {
        let visual = self.visual();
        if let Key::Char(c) = key {
            let count = if self.pending.op.is_some() { &mut self.pending.more } else { &mut self.pending.count };
            if let Some(d) = c.to_digit(10).filter(|&d| d > 0 || count.is_some()) {
                *count = Some((count.unwrap_or(0) * 10 + d as usize).min(MOST));
                return false;
            }
            let wait = match c {
                '"' if self.pending.op.is_none() => Some(Wait::Register),
                'g' => Some(Wait::G),
                'z' if self.pending.op.is_none() => Some(Wait::Z),
                'f' | 'F' | 't' | 'T' => Some(Wait::Find { forward: c.is_lowercase(), till: c.eq_ignore_ascii_case(&'t') }),
                'r' if self.pending.op.is_none() => Some(Wait::Replace),
                'i' | 'a' if visual || self.pending.op.is_some() => Some(Wait::Object { around: c == 'a' }),
                '\'' | '`' => Some(Wait::Name),
                'm' | '@' if self.pending.op.is_none() => Some(Wait::Name),
                'q' if self.pending.op.is_none() && !visual => {
                    self.macros = !self.macros;
                    if !self.macros {
                        return true;
                    }
                    Some(Wait::Name)
                }
                _ => None,
            };
            if wait.is_some() {
                self.pending.wait = wait;
                return false;
            }
            if matches!(c, '/' | '?') || (c == ':' && self.pending.op.is_none()) {
                self.prompt = Some(Prompt { kind: c, text: String::new(), from: self.cursor, query: Query::default() });
                return false;
            }
            if let Some(op) = self.pending.op {
                if doubled(op, c) {
                    return self.act(Act::Operate(op, Target::Lines), s);
                }
            }
        }
        if let Some(motion) = motion(key, self.config.rows, self.pending.op.is_some()) {
            return self.go(motion, s);
        }
        if self.pending.op.is_some() {
            return true;
        }
        if visual {
            self.visual_key(key, s)
        } else {
            self.normal_key(key, s)
        }
    }

    fn normal_key(&mut self, key: Key, s: &mut dyn Surface) -> bool {
        let to_end = |op| Act::Operate(op, Target::Motion(Motion::LineEnd));
        let act = match key {
            Key::Char(c) => match c {
                'd' => return self.operator(Op::Delete),
                'c' => return self.operator(Op::Change),
                'y' => return self.operator(Op::Yank),
                '>' => return self.operator(Op::Indent),
                '<' => return self.operator(Op::Outdent),
                'x' => Act::Operate(Op::Delete, Target::Motion(Motion::Right)),
                'X' => Act::Operate(Op::Delete, Target::Motion(Motion::Left)),
                's' => Act::Operate(Op::Change, Target::Motion(Motion::Right)),
                'S' => Act::Operate(Op::Change, Target::Lines),
                'D' => to_end(Op::Delete),
                'C' => to_end(Op::Change),
                'Y' => Act::Operate(Op::Yank, Target::Lines),
                'i' => Act::Insert(Start::Here),
                'a' => Act::Insert(Start::After),
                'I' => Act::Insert(Start::FirstChar),
                'A' => Act::Insert(Start::LineEnd),
                'o' => Act::Insert(Start::Below),
                'O' => Act::Insert(Start::Above),
                'p' => Act::Put { before: false, past: false },
                'P' => Act::Put { before: true, past: false },
                'J' => Act::Join(true),
                '~' => Act::Flip,
                'v' | 'V' => {
                    self.anchor = self.cursor;
                    self.mode = if c == 'v' { Mode::Visual } else { Mode::VisualLine };
                    return true;
                }
                'u' => return self.undo(true, s),
                '.' => return self.repeat(s),
                _ => return true,
            },
            Key::Ctrl('r') => return self.undo(false, s),
            Key::Ctrl('e' | 'y') => return self.scroll_rows(key, s),
            Key::Delete => Act::Operate(Op::Delete, Target::Motion(Motion::Right)),
            _ => return true,
        };
        self.act(act, s)
    }

    fn visual_key(&mut self, key: Key, s: &mut dyn Surface) -> bool {
        // The capital letters work on whole lines.
        let whole = |c: char| matches!(c, 'D' | 'X' | 'Y' | 'C' | 'S' | 'R');
        let op = match key {
            Key::Char(c) => match c {
                'd' | 'x' | 'D' | 'X' => Op::Delete,
                'c' | 's' | 'C' | 'S' | 'R' => Op::Change,
                'y' | 'Y' => Op::Yank,
                '>' => Op::Indent,
                '<' => Op::Outdent,
                'u' => Op::Lower,
                'U' => Op::Upper,
                '~' => Op::Flip,
                'J' => Op::Join(true),
                'p' => Op::Put { keep: false },
                'P' => Op::Put { keep: true },
                'o' | 'O' => {
                    std::mem::swap(&mut self.anchor, &mut self.cursor);
                    self.goal = None;
                    return true;
                }
                'v' | 'V' => {
                    let mode = if c == 'v' { Mode::Visual } else { Mode::VisualLine };
                    if self.mode == mode {
                        self.leave_visual();
                        self.clamp(s);
                    } else {
                        self.mode = mode;
                    }
                    return true;
                }
                'I' | 'A' => {
                    let (a, b) = self.ends();
                    let line = self.mode == Mode::VisualLine;
                    self.leave_visual();
                    self.cursor = match c {
                        'I' if line => Pos::new(a.line, 0),
                        'I' => a,
                        _ if line => Pos::new(b.line, cells(s, b.line).last()),
                        _ => b,
                    };
                    return self.act(Act::Insert(if c == 'I' { Start::Here } else { Start::After }), s);
                }
                _ => return true,
            },
            Key::Ctrl('e' | 'y') => return self.scroll_rows(key, s),
            Key::Delete | Key::Backspace => Op::Delete,
            _ => return true,
        };
        if matches!(key, Key::Char(c) if whole(c)) {
            self.mode = Mode::VisualLine;
        }
        let target = self.selection_target(s);
        self.act(Act::Operate(op, target), s)
    }

    /// The key a command was waiting for.
    fn waited(&mut self, wait: Wait, key: Key, s: &mut dyn Surface) -> bool {
        let c = match key {
            Key::Char(c) => c,
            Key::Enter if wait == Wait::Replace => '\n',
            Key::Tab if wait == Wait::Replace => '\t',
            _ => return true,
        };
        match wait {
            Wait::Register => {
                if !(c.is_ascii_alphanumeric() || matches!(c, '"' | '_' | '+' | '*')) {
                    return true;
                }
                self.pending.register = Some(if c == '*' { '+' } else { c });
                false
            }
            Wait::Find { forward, till } => self.go(Motion::Find { c, forward, till }, s),
            Wait::Replace if self.visual() => {
                let target = self.selection_target(s);
                self.act(Act::Operate(Op::Replace(c), target), s)
            }
            Wait::Replace => self.act(Act::Replace(c), s),
            Wait::Object { around } => match Object::new(c) {
                Some(object) if self.visual() => self.extend(object, around, s),
                Some(object) => match self.pending.op {
                    Some(op) => self.act(Act::Operate(op, Target::Object(object, around)), s),
                    None => true,
                },
                None => true,
            },
            Wait::Name => {
                self.message = Some("Marks and macros aren't part of Vim mode here".to_owned());
                true
            }
            Wait::Z => {
                let by = match c {
                    't' => Scroll::Top,
                    'z' | '.' => Scroll::Middle,
                    'b' | '-' => Scroll::Bottom,
                    _ => return true,
                };
                s.scroll(by, self.cursor);
                true
            }
            Wait::G => self.g_key(c, s),
        }
    }

    /// The key after `g`.
    fn g_key(&mut self, c: char, s: &mut dyn Surface) -> bool {
        let motion = match c {
            'g' => Motion::First,
            'e' => Motion::WordEndBack { big: false },
            'E' => Motion::WordEndBack { big: true },
            'j' => Motion::RowDown,
            'k' => Motion::RowUp,
            '0' => Motion::RowStart,
            '$' => Motion::RowEnd,
            '_' => Motion::LastChar,
            '*' => Motion::WordHere { forward: true, whole: false },
            '#' => Motion::WordHere { forward: false, whole: false },
            _ => {
                let op = match c {
                    'u' => Op::Lower,
                    'U' => Op::Upper,
                    '~' => Op::Flip,
                    'J' if self.visual() => Op::Join(false),
                    'J' if self.pending.op.is_none() => return self.act(Act::Join(false), s),
                    'p' | 'P' if !self.visual() && self.pending.op.is_none() => return self.act(Act::Put { before: c == 'P', past: true }, s),
                    'v' if self.pending.op.is_none() => {
                        if let Some((mode, anchor, cursor)) = self.old {
                            let fit = |p: Pos| Pos::new(p.line.min(s.lines() - 1), p.col);
                            (self.mode, self.anchor, self.cursor) = (mode, fit(anchor), fit(cursor));
                            self.clamp(s);
                        }
                        return true;
                    }
                    _ => return true,
                };
                if self.visual() {
                    let target = self.selection_target(s);
                    return self.act(Act::Operate(op, target), s);
                }
                return match self.pending.op {
                    // `gugu`, as `guu`.
                    Some(old) if old == op => self.act(Act::Operate(op, Target::Lines), s),
                    Some(_) => true,
                    None => self.operator(op),
                };
            }
        };
        self.go(motion, s)
    }

    fn operator(&mut self, op: Op) -> bool {
        self.pending.op = Some(op);
        false
    }

    fn scroll_rows(&mut self, key: Key, s: &mut dyn Surface) -> bool {
        let rows = self.pending.total().unwrap_or(1) as f32;
        if let Some(to) = s.scroll(Scroll::Rows(if key == Key::Ctrl('e') { rows } else { -rows }), self.cursor) {
            self.cursor = to;
            self.clamp(s);
        }
        true
    }

    // ---- The line at the bottom

    fn prompt_key(&mut self, key: Key, s: &mut dyn Surface) {
        let Some(prompt) = &mut self.prompt else { return };
        match key {
            Key::Char(c) => prompt.text.push(c),
            Key::Backspace | Key::Ctrl('h') if !prompt.text.is_empty() => {
                prompt.text.pop();
            }
            Key::Ctrl('u') => prompt.text.clear(),
            Key::Ctrl('w') => {
                let before = prompt.text.trim_end().char_indices().rfind(|(_, c)| c.is_whitespace());
                let kept = before.map_or(0, |(i, c)| i + c.len_utf8());
                prompt.text.truncate(kept);
            }
            Key::Up => {
                if let (true, Some(query)) = (prompt.kind != ':', &self.query) {
                    prompt.text.clone_from(&query.text);
                }
            }
            Key::Esc | Key::Backspace | Key::Ctrl('[' | 'c' | 'h') => {
                self.cursor = prompt.from;
                self.prompt = None;
                self.pending = Pending::default();
                self.clamp(s);
                return;
            }
            Key::Enter => {
                let Some(Prompt { kind, text, from, .. }) = self.prompt.take() else { return };
                self.cursor = from;
                self.clamp(s);
                if kind == ':' {
                    self.command_line(text.trim(), s);
                    self.pending = Pending::default();
                    return;
                }
                if !text.is_empty() {
                    self.query = Some(Query::typed(&text));
                }
                self.forward = kind == '/';
                if self.go(Motion::Again { back: false }, s) {
                    self.pending = Pending::default();
                }
                return;
            }
            _ => return,
        }
        self.preview(s);
    }

    /// Show the match while its search is typed.
    fn preview(&mut self, s: &dyn Surface) {
        let Some(prompt) = &mut self.prompt else { return };
        if prompt.kind == ':' {
            return;
        }
        prompt.query = Query::typed(&prompt.text);
        // The text may be shorter than when the search began.
        if prompt.from.line >= s.lines() {
            prompt.from = Pos::new(s.lines() - 1, 0);
        }
        let found = motions::search(s, prompt.from, &prompt.query, prompt.kind == '/');
        self.cursor = found.filter(|_| self.pending.op.is_none()).unwrap_or(prompt.from);
    }

    fn command_line(&mut self, line: &str, s: &mut dyn Surface) {
        match line {
            "" => {}
            "w" | "write" | "up" | "update" => {
                s.save();
            }
            "noh" | "nohl" | "nohlsearch" => self.marked = false,
            "$" => self.goto(s.lines() - 1, s),
            _ => match line.parse::<usize>() {
                Ok(n) => self.goto(n.saturating_sub(1).min(s.lines() - 1), s),
                Err(_) => self.message = Some(format!("“:{line}” isn't part of Vim mode here")),
            },
        }
    }

    fn goto(&mut self, line: usize, s: &dyn Surface) {
        self.cursor = first_char(s, line);
        self.goal = None;
    }

    // ---- Motions

    /// Move by a motion, or give it to the operator that waits for one.
    fn go(&mut self, motion: Motion, s: &mut dyn Surface) -> bool {
        if let Some(op) = self.pending.op {
            return self.act(Act::Operate(op, Target::Motion(motion)), s);
        }
        if let Motion::Pages { half, down } = motion {
            // The view moves along with the cursor.
            let pages = if half { 0.5 } else { 1.0 };
            let pages = if down { pages } else { -pages } * if half { 1.0 } else { self.pending.total().unwrap_or(1) as f32 };
            s.scroll(Scroll::Pages(pages), self.cursor);
        }
        if let Some((to, _)) = self.follow(motion, self.pending.total(), None, s) {
            self.cursor = to;
            self.clamp(s);
        }
        true
    }

    /// Where a motion leads from the cursor, and what an operator takes of
    /// the way there. `None` when it leads nowhere.
    fn follow(&mut self, motion: Motion, count: Option<usize>, op: Option<Op>, s: &dyn Surface) -> Option<(Pos, Kind)> {
        use Kind::{Exclusive, Inclusive, Lines};
        let at = self.cursor;
        let n = count.unwrap_or(1).max(1);
        let vertical = matches!(motion, Motion::Up | Motion::Down | Motion::RowUp | Motion::RowDown | Motion::Pages { .. });
        let goal = if vertical { *self.goal.get_or_insert_with(|| s.goal(at)) } else { Goal::END };
        if !vertical {
            self.goal = None;
        }
        let line = |to: usize| Pos::new(to, at.col);
        Some(match motion {
            Motion::Left => {
                let c = cells(s, at.line);
                let i = c.cell(at.col);
                (Pos::new(at.line, c.col(i.checked_sub(1)?.saturating_sub(n - 1))), Exclusive)
            }
            Motion::Right => {
                let c = cells(s, at.line);
                let i = c.cell(at.col);
                if i >= c.count() && op != Some(Op::Change) {
                    return None;
                }
                (Pos::new(at.line, c.col((i + n).min(c.count()))), Exclusive)
            }
            Motion::Back | Motion::On => {
                let (mut line, mut c) = (at.line, cells(s, at.line));
                let mut i = c.cell(at.col);
                for _ in 0..n {
                    if motion == Motion::On {
                        i += 1;
                        if i >= c.count() && line + 1 < s.lines() {
                            (line, i) = (line + 1, 0);
                            c = cells(s, line);
                        }
                    } else if i > 0 {
                        i -= 1;
                    } else if line > 0 {
                        line -= 1;
                        c = cells(s, line);
                        i = c.count().saturating_sub(1);
                    }
                }
                (Pos::new(line, c.col(i)), Exclusive)
            }
            Motion::Up | Motion::Down => {
                let down = motion == Motion::Down;
                let mut to = s.next_line(at.line, goal, down)?;
                for _ in 1..n {
                    let Some(next) = s.next_line(to, goal, down) else { break };
                    to = next;
                }
                (Pos::new(to, s.col_at(to, goal)), Lines)
            }
            Motion::RowUp | Motion::RowDown => {
                let down = motion == Motion::RowDown;
                let mut to = s.next_row(at, goal, down)?;
                for _ in 1..n {
                    let Some(next) = s.next_row(to, goal, down) else { break };
                    to = next;
                }
                (to, Exclusive)
            }
            Motion::Pages { half, down } => {
                let pages = if half { 0.5 } else { 1.0 };
                (s.pages(at, goal, if down { pages } else { -pages } * if half { 1.0 } else { n as f32 }), Lines)
            }
            Motion::LineStart => (line(at.line).at(0), Exclusive),
            Motion::FirstChar => (first_char(s, at.line), Exclusive),
            Motion::LineEnd | Motion::LastChar => {
                let to = (at.line + n - 1).min(s.lines() - 1);
                let c = cells(s, to);
                if motion == Motion::LineEnd {
                    self.goal = Some(Goal::END);
                    // A selection takes the line break too.
                    let end = if self.visual() && op.is_none() { c.len } else { c.last() };
                    (Pos::new(to, end), if c.count() == 0 { Exclusive } else { Inclusive })
                } else {
                    let text = s.line(to);
                    let end = text.trim_end().chars().count();
                    (Pos::new(to, c.col(c.cell(end.saturating_sub(1)))), if end == 0 { Exclusive } else { Inclusive })
                }
            }
            Motion::RowStart => (line(at.line).at(s.row(at).0), Exclusive),
            Motion::RowEnd => {
                let c = cells(s, at.line);
                let end = s.row(at).1;
                (line(at.line).at(c.col(c.cell(end).saturating_sub(1))), Inclusive)
            }
            Motion::Column => {
                let c = cells(s, at.line);
                (Pos::new(at.line, c.col((n - 1).min(c.count()))), Exclusive)
            }
            Motion::LineUp => (first_char(s, at.line.checked_sub(n)?), Lines),
            Motion::LineDown => (first_char(s, Some(at.line + n).filter(|&l| l < s.lines())?), Lines),
            Motion::First => (first_char(s, (n - 1).min(s.lines() - 1)), Lines),
            Motion::Last => (first_char(s, count.map_or(usize::MAX, |n| n.max(1) - 1).min(s.lines() - 1)), Lines),
            Motion::Word { big } => {
                let here = cells(s, at.line);
                let blank = self.cursor.col >= here.len || s.line(at.line).chars().nth(at.col).is_some_and(char::is_whitespace);
                if op == Some(Op::Change) && !blank {
                    // `cw` leaves the space after the word.
                    (motions::word_end(s, at, n, big, true), Inclusive)
                } else {
                    (motions::word_forward(s, at, n, big, op.is_some()), Exclusive)
                }
            }
            Motion::WordEnd { big } => (motions::word_end(s, at, n, big, false), Inclusive),
            Motion::WordBack { big } => (motions::word_back(s, at, n, big), Exclusive),
            Motion::WordEndBack { big } => (motions::word_end_back(s, at, n, big), Inclusive),
            Motion::Sentence { down } => (motions::sentence(s, at, n, down), Exclusive),
            Motion::Paragraph { down } => (motions::paragraph(s, at.line, n, down), Exclusive),
            Motion::Match => match count {
                Some(percent) => (first_char(s, (percent.min(100) * s.lines()).div_ceil(100).saturating_sub(1)), Lines),
                None => (motions::matching(s, at)?, Inclusive),
            },
            Motion::Find { c, forward, till } => {
                self.found = Some((c, forward, till));
                (motions::find_char(s, at, c, forward, till, n, false)?, if forward { Inclusive } else { Exclusive })
            }
            Motion::FindAgain { back } => {
                let (c, forward, till) = self.found?;
                let forward = forward != back;
                (motions::find_char(s, at, c, forward, till, n, true)?, if forward { Inclusive } else { Exclusive })
            }
            Motion::ViewTop | Motion::ViewMiddle | Motion::ViewBottom => {
                let (top, bottom) = s.in_view();
                let to = match motion {
                    Motion::ViewTop => (top + n - 1).min(bottom),
                    Motion::ViewBottom => (bottom + 1).saturating_sub(n).max(top),
                    _ => (top + bottom) / 2,
                };
                (first_char(s, to), Lines)
            }
            Motion::Again { back } => (self.search(n, back, s)?, Exclusive),
            Motion::WordHere { forward, whole } => {
                let (start, mut query) = motions::word_under(s, at)?;
                query.whole &= whole;
                self.query = Some(query);
                self.forward = forward;
                self.cursor = start;
                let found = self.search(n, false, s);
                self.cursor = at;
                (found?, Exclusive)
            }
        })
    }

    fn search(&mut self, n: usize, back: bool, s: &dyn Surface) -> Option<Pos> {
        let query = self.query.clone()?;
        self.marked = true;
        let mut to = self.cursor;
        for _ in 0..n {
            let Some(found) = motions::search(s, to, &query, self.forward != back) else {
                self.message = Some(format!("Not found: {}", query.text));
                return None;
            };
            to = found;
        }
        Some(to)
    }

    /// Keep the cursor on a character: the last one of a line at most, or in
    /// a selection the line's break.
    fn clamp(&mut self, s: &dyn Surface) {
        let visual = self.visual();
        let fit = |p: Pos| {
            let line = p.line.min(s.lines() - 1);
            let c = cells(s, line);
            let last = if visual { c.len } else { c.last() };
            Pos::new(line, c.col(c.cell(p.col)).min(last))
        };
        self.cursor = fit(self.cursor);
        if visual {
            self.anchor = fit(self.anchor);
        }
    }

    // ---- Selections

    fn leave_visual(&mut self) {
        self.old = Some((self.mode, self.anchor, self.cursor));
        self.mode = Mode::Normal;
    }

    fn ends(&self) -> (Pos, Pos) {
        (self.anchor.min(self.cursor), self.anchor.max(self.cursor))
    }

    /// What is selected.
    pub(crate) fn selection(&self, s: &dyn Surface) -> Span {
        let (a, b) = self.ends();
        if self.mode == Mode::VisualLine {
            let (first, last) = s.selected(a.line, b.line);
            return Span::Lines(first, last);
        }
        // On a line's break, that is part of it.
        let end = if b.col >= cells(s, b.line).len && b.line + 1 < s.lines() { Pos::new(b.line + 1, 0) } else { after(s, b) };
        Span::Chars(a, end)
    }

    fn selection_target(&self, s: &dyn Surface) -> Target {
        let (a, b) = self.ends();
        Target::Selection(match self.selection(s) {
            Span::Lines(..) => Shape::Lines(b.line - a.line + 1),
            Span::Chars(a, b) if a.line == b.line => Shape::Chars { lines: 0, col: b.col - a.col },
            Span::Chars(a, b) => Shape::Chars { lines: b.line - a.line, col: b.col },
        })
    }

    /// `iw` and the like in a selection: select it, or go on from what is
    /// selected.
    fn extend(&mut self, object: Object, around: bool, s: &dyn Surface) -> bool {
        let count = self.pending.total().unwrap_or(1);
        let fresh = self.anchor == self.cursor;
        let selected = self.selection(s);
        let mut span = object.span(s, self.cursor, count, around);
        let mut from = None;
        if !fresh && self.cursor > self.anchor {
            match object {
                Object::Pair(..) if span.is_some_and(|sp| covers(selected, sp)) => {
                    span = object.span(s, self.cursor, count + 1, around);
                }
                Object::Word { .. } | Object::Sentence | Object::Paragraph => {
                    let next = match (object, selected) {
                        (Object::Paragraph, _) => Pos::new(self.cursor.line + 1, 0),
                        (_, Span::Chars(_, end)) => end,
                        _ => return true,
                    };
                    if next.line >= s.lines() || (object != Object::Paragraph && next.col >= cells(s, next.line).len) {
                        return true;
                    }
                    span = object.span(s, next, count, around);
                    from = Some(self.anchor);
                }
                _ => {}
            }
        }
        match span {
            Some(Span::Lines(a, b)) => {
                self.mode = Mode::VisualLine;
                self.anchor = from.unwrap_or(Pos::new(a, 0));
                self.cursor = Pos::new(b, 0);
            }
            Some(Span::Chars(a, b)) if a < b => {
                self.mode = Mode::Visual;
                self.anchor = from.unwrap_or(a);
                // The last character inside.
                self.cursor = if b.col > 0 {
                    let c = cells(s, b.line);
                    Pos::new(b.line, c.col(c.cell(b.col - 1)))
                } else {
                    Pos::new(b.line - 1, cells(s, b.line - 1).len)
                };
            }
            _ => {}
        }
        self.goal = None;
        true
    }

    // ---- Changes

    /// Carry out a command that is complete.
    fn act(&mut self, act: Act, s: &mut dyn Surface) -> bool {
        let cmd = Command { count: self.pending.total(), register: self.pending.register, act };
        self.run(cmd, None, s);
        true
    }

    /// `.`: the last change again, from here.
    fn repeat(&mut self, s: &mut dyn Surface) -> bool {
        let Some((mut cmd, typed)) = self.last.clone() else { return true };
        if let Some(count) = self.pending.total() {
            cmd.count = Some(count);
        }
        self.run(cmd, Some(typed), s);
        true
    }

    fn undo(&mut self, back: bool, s: &mut dyn Surface) -> bool {
        for _ in 0..self.pending.total().unwrap_or(1) {
            let Some(at) = (if back { s.undo() } else { s.redo() }) else {
                self.message = Some(if back { "Nothing to undo" } else { "Nothing to redo" }.to_owned());
                break;
            };
            self.cursor = at;
        }
        self.goal = None;
        self.clamp(s);
        true
    }

    /// Run a command. `typed` is what to type where it leads to insert mode,
    /// when it is run again.
    fn run(&mut self, cmd: Command, typed: Option<Vec<Typed>>, s: &mut dyn Surface) {
        // The clipboard answers a moment later, and then this runs again.
        let puts = matches!(cmd.act, Act::Put { .. } | Act::Operate(Op::Put { .. }, _));
        if puts && self.reads_clipboard(cmd.register) && !self.registers.iter().any(|(name, _)| *name == '+') {
            self.asked = Some(cmd);
            s.ask_clipboard();
            return;
        }
        s.group(true, self.cursor);
        let changed = self.perform(cmd, s);
        if self.mode == Mode::Insert {
            if let Some(typed) = typed {
                self.cursor = s.type_in(self.cursor, &typed);
                if let Some(insert) = &mut self.insert {
                    insert.typed = typed;
                }
                self.leave_insert(s);
            }
            return;
        }
        let yank = matches!(cmd.act, Act::Operate(Op::Yank, _));
        if changed && !yank {
            self.last = Some((cmd, Vec::new()));
        }
        self.goal = None;
        self.clamp(s);
        s.group(false, self.cursor);
    }

    fn reads_clipboard(&self, register: Option<char>) -> bool {
        register == Some('+') || (self.config.clipboard && matches!(register, None | Some('"')))
    }

    fn perform(&mut self, cmd: Command, s: &mut dyn Surface) -> bool {
        let n = cmd.count.unwrap_or(1).max(1);
        match cmd.act {
            Act::Operate(op, target) => {
                let Some(span) = self.target(op, target, cmd.count, s) else { return false };
                let steps = if matches!(target, Target::Selection(_)) { n } else { 1 };
                self.operate(op, span, target, cmd.register, steps, s);
                if op == Op::Change {
                    self.begin(cmd);
                }
                true
            }
            Act::Insert(start) => {
                let line = self.cursor.line;
                self.cursor = match start {
                    Start::Here => self.cursor,
                    Start::After => after(s, self.cursor),
                    Start::FirstChar => {
                        let c = cells(s, line);
                        // Past the indentation, also when that is all there is.
                        let all_blank = s.line(line).trim().is_empty();
                        Pos::new(line, if all_blank { c.len } else { c.col(c.indent()) })
                    }
                    Start::LineEnd => Pos::new(line, cells(s, line).len),
                    Start::Below | Start::Above => s.open(line, start == Start::Below),
                };
                self.begin(cmd);
                true
            }
            Act::Put { before, past } => {
                let Some(register) = self.read(cmd.register).filter(|r| self.fits(r, n, s)) else { return false };
                self.put(&register, n, before, past, s);
                true
            }
            Act::Replace(c) => {
                let line = cells(s, self.cursor.line);
                let i = line.cell(self.cursor.col);
                if i + n > line.count() {
                    return false;
                }
                let end = Pos::new(self.cursor.line, line.col(i + n));
                if c == '\n' {
                    self.cursor = s.part(Span::Chars(self.cursor, end));
                } else {
                    s.rewrite(Span::Chars(self.cursor, end), &|text| cells_replaced(text, c));
                    self.cursor.col += n - 1;
                }
                true
            }
            Act::Flip => {
                let line = cells(s, self.cursor.line);
                let i = line.cell(self.cursor.col);
                if line.count() == 0 {
                    return false;
                }
                let end = Pos::new(self.cursor.line, line.col((i + n).min(line.count())));
                s.rewrite(Span::Chars(self.cursor, end), &flip);
                self.cursor = end;
                true
            }
            Act::Join(space) => self.join(self.cursor.line, n.max(2) - 1, space, s),
        }
    }

    fn join(&mut self, line: usize, times: usize, space: bool, s: &mut dyn Surface) -> bool {
        let Some(at) = s.join(line, times, space) else { return false };
        self.cursor = at;
        true
    }

    /// What the operator takes, moving the cursor where it starts.
    fn target(&mut self, op: Op, target: Target, count: Option<usize>, s: &mut dyn Surface) -> Option<Span> {
        let at = self.cursor;
        let n = count.unwrap_or(1).max(1);
        match target {
            Target::Lines => Some(Span::Lines(at.line, (at.line + n - 1).min(s.lines() - 1))),
            Target::Object(object, around) => object.span(s, at, n, around),
            Target::Selection(shape) => {
                let mut span = match shape {
                    _ if self.visual() => {
                        let span = self.selection(s);
                        self.leave_visual();
                        span
                    }
                    Shape::Lines(lines) => {
                        let (first, last) = s.selected(at.line, (at.line + lines - 1).min(s.lines() - 1));
                        Span::Lines(first, last)
                    }
                    Shape::Chars { lines, col } => {
                        let line = at.line + lines;
                        if line >= s.lines() {
                            let last = s.lines() - 1;
                            Span::Chars(at, Pos::new(last, cells(s, last).len))
                        } else {
                            let c = cells(s, line);
                            let col = if lines == 0 { at.col + col } else { col };
                            Span::Chars(at, Pos::new(line, c.col(c.cell(col))))
                        }
                    }
                };
                if let (Op::Change, Span::Chars(a, b)) = (op, &mut span) {
                    // The text changes, the line break stays.
                    if b.col == 0 && b.line > a.line {
                        *b = Pos::new(b.line - 1, cells(s, b.line - 1).len);
                    }
                }
                Some(span)
            }
            Target::Motion(motion) => {
                let (to, kind) = self.follow(motion, count, Some(op), s)?;
                let (a, mut b) = (at.min(to), at.max(to));
                match kind {
                    Kind::Lines => return Some(Span::Lines(a.line, b.line)),
                    Kind::Inclusive => b = after(s, b),
                    Kind::Exclusive => {
                        if b.col == 0 && b.line > a.line {
                            // Not the start of the next line but the end of the
                            // one before; from the start of a line, whole ones.
                            if a.col <= first_char(s, a.line).col {
                                return Some(Span::Lines(a.line, b.line - 1));
                            }
                            b = Pos::new(b.line - 1, cells(s, b.line - 1).len);
                        }
                    }
                }
                // `cw` and `C` on nothing still lead to insert mode.
                (a < b || op == Op::Change).then_some(Span::Chars(a, b))
            }
        }
    }

    fn operate(&mut self, op: Op, span: Span, target: Target, register: Option<char>, steps: usize, s: &mut dyn Surface) {
        let (first, last) = span.lines();
        let start = match span {
            Span::Chars(a, _) => a,
            Span::Lines(a, _) => Pos::new(a, 0),
        };
        let whole = matches!(span, Span::Lines(..));
        let selected = matches!(target, Target::Selection(_));
        if op != Op::Yank && start < self.cursor && !(whole && first == self.cursor.line) {
            // Undo goes to where it starts, not to the cursor below that.
            s.group(false, start);
            s.group(true, start);
        }
        match op {
            Op::Yank | Op::Delete | Op::Change => {
                if register != Some('_') {
                    let text = s.copy(span);
                    self.write(register, Register { text, lines: whole }, op == Op::Yank, s);
                }
                match (op, span) {
                    (Op::Yank, Span::Lines(..)) if !selected => self.cursor.line = self.cursor.line.min(first),
                    (Op::Yank, _) => self.cursor = start,
                    (Op::Change, Span::Lines(a, b)) => self.cursor = s.clear(a, b),
                    (Op::Delete, Span::Lines(..)) => {
                        let at = s.delete(span);
                        self.cursor = first_char(s, at.line.min(s.lines() - 1));
                    }
                    _ => self.cursor = s.delete(span),
                }
            }
            Op::Indent | Op::Outdent => {
                let by = steps as isize;
                s.indent(first, last, if op == Op::Indent { by } else { -by });
                self.cursor = first_char(s, first.min(s.lines() - 1));
            }
            Op::Lower | Op::Upper | Op::Flip | Op::Replace(_) => {
                match op {
                    Op::Lower => s.rewrite(span, &str::to_lowercase),
                    Op::Upper => s.rewrite(span, &str::to_uppercase),
                    Op::Replace(c) => s.rewrite(span, &|text| cells_replaced(text, c)),
                    _ => s.rewrite(span, &flip),
                }
                if !whole || selected {
                    self.cursor = start;
                } else {
                    self.cursor.line = first;
                }
            }
            Op::Join(space) => {
                self.join(first, (last - first).max(1), space, s);
            }
            Op::Put { keep } => {
                let Some(put) = self.read(register).filter(|r| self.fits(r, steps, s)) else { return };
                let old = Register { text: s.copy(span), lines: whole };
                let ends = whole && last + 1 >= s.lines();
                let n = steps;
                if !whole && put.lines {
                    // Whole lines in the middle of one part it in two.
                    self.cursor = s.part(span);
                    self.put(&put, n, true, false, s);
                } else {
                    let at = s.delete(span);
                    self.cursor = at;
                    if !whole {
                        let end = s.put(at, &repeated(&put.text, n, ""));
                        self.cursor = self.put_end(at, end, &put.text, s);
                    } else if ends && first == 0 {
                        // Every line was selected: the empty one left is typed in.
                        s.put(at, &repeated(&put.text, n, if put.lines { "\n" } else { "" }));
                    } else {
                        self.put(&Register { lines: true, ..put }, n, !ends, false, s);
                    }
                }
                if !keep {
                    self.write(None, old, false, s);
                }
            }
        }
    }

    /// Whether a register can go in `n` times.
    fn fits(&mut self, register: &Register, n: usize, s: &dyn Surface) -> bool {
        // A line break goes between lines put in, and may take two bytes.
        let breaks = register.text.matches('\n').count() + usize::from(register.lines);
        let fits = (register.text.len() + 2 * breaks).saturating_mul(n) <= s.room();
        if !fits {
            self.message = Some("That's too much text for one document".to_owned());
        }
        fits
    }

    fn put(&mut self, register: &Register, n: usize, before: bool, past: bool, s: &mut dyn Surface) {
        let at = self.cursor;
        if register.lines {
            let (first, last) = s.put_lines(at.line, !before, &repeated(&register.text, n, "\n"));
            self.cursor = if past { Pos::new((last + 1).min(s.lines() - 1), 0) } else { first_char(s, first) };
            return;
        }
        if register.text.is_empty() {
            return;
        }
        let from = if before { at } else { after(s, at) };
        let end = s.put(from, &repeated(&register.text, n, ""));
        self.cursor = if past { end } else { self.put_end(from, end, &register.text, s) };
    }

    /// Where the cursor goes after text put in: its last character, or its
    /// first when it has more than one line.
    fn put_end(&self, from: Pos, end: Pos, text: &str, s: &dyn Surface) -> Pos {
        if text.contains('\n') || end <= from {
            return from;
        }
        let c = cells(s, end.line);
        Pos::new(end.line, c.col(c.cell(end.col).saturating_sub(1)))
    }

    // ---- Insert mode

    fn begin(&mut self, cmd: Command) {
        let times = if matches!(cmd.act, Act::Insert(_)) { cmd.count.unwrap_or(1).max(1) } else { 1 };
        self.insert = Some(Insert { cmd, typed: Vec::new(), times });
        self.mode = Mode::Insert;
        self.goal = None;
        self.tapped = None;
    }

    fn insert_key(&mut self, key: Key, s: &mut dyn Surface) {
        if matches!(key, Key::Esc | Key::Ctrl('[' | 'c')) {
            self.leave_insert(s);
        }
    }

    /// Remember what was typed, for `.`.
    fn keep_insert(&mut self) {
        if let Some(Insert { cmd, typed, .. }) = self.insert.take() {
            if !typed.is_empty() || !matches!(cmd.act, Act::Insert(Start::Here | Start::After | Start::FirstChar | Start::LineEnd)) {
                self.last = Some((cmd, typed));
            }
        }
    }

    fn leave_insert(&mut self, s: &mut dyn Surface) {
        if let Some(Insert { cmd, typed, times }) = &self.insert {
            // `3ihi`: the rest of the times.
            let opens = match cmd.act {
                Act::Insert(start @ (Start::Below | Start::Above)) => Some(start == Start::Below),
                _ => None,
            };
            if let (None, [Typed::Text(text)]) = (opens, typed.as_slice()) {
                let again = (times - 1).min(s.room() / text.len().max(1));
                if again > 0 && !text.is_empty() {
                    self.cursor = s.type_in(self.cursor, &[Typed::Text(repeated(text, again, ""))]);
                }
            } else {
                let long: usize = typed.iter().map(|t| if let Typed::Text(t) | Typed::Paste(t) | Typed::Link(t) = t { t.len() } else { 1 }).sum();
                for _ in 0..(times - 1).min(MOST_AGAIN).min(s.room() / long.max(1)) {
                    if let Some(below) = opens {
                        self.cursor = s.open(self.cursor.line, below);
                    }
                    self.cursor = s.type_in(self.cursor, typed);
                }
            }
        }
        self.keep_insert();
        self.mode = Mode::Normal;
        self.goal = None;
        self.tapped = None;
        let c = cells(s, self.cursor.line);
        self.cursor.col = c.col(c.cell(self.cursor.col).saturating_sub(1));
        self.clamp(s);
        s.group(false, self.cursor);
    }

    // ---- Registers

    fn store(&mut self, name: char, register: Register) {
        match self.registers.iter_mut().find(|(n, _)| *n == name) {
            Some((_, r)) => *r = register,
            None => self.registers.push((name, register)),
        }
    }

    fn write(&mut self, name: Option<char>, register: Register, yank: bool, s: &mut dyn Surface) {
        let mut register = register;
        match name {
            Some('_') => return,
            Some('+') => s.set_clipboard(clip(&register)),
            Some(c) if c.is_ascii_alphabetic() => {
                let to = c.to_ascii_lowercase();
                if let Some((_, old)) = self.registers.iter().find(|(n, _)| *n == to).filter(|_| c.is_ascii_uppercase()) {
                    // A capital adds to what is there.
                    let lines = old.lines || register.lines;
                    let between = if lines { "\n" } else { "" };
                    register = Register { text: format!("{}{between}{}", old.text, register.text), lines };
                }
                self.store(to, register.clone());
            }
            _ => {
                if yank {
                    self.store('0', register.clone());
                }
                if self.config.clipboard {
                    s.set_clipboard(clip(&register));
                }
            }
        }
        self.store('"', register);
    }

    fn read(&mut self, name: Option<char>) -> Option<Register> {
        if self.reads_clipboard(name) {
            // Read once: the clipboard may hold something else next time.
            let i = self.registers.iter().position(|(n, _)| *n == '+')?;
            return Some(self.registers.swap_remove(i).1).filter(|r| r.lines || !r.text.is_empty());
        }
        let name = name.unwrap_or('"').to_ascii_lowercase();
        self.registers.iter().find(|(n, _)| *n == name).map(|(_, r)| r.clone())
    }
}

impl Pos {
    fn at(self, col: usize) -> Self {
        Self { col, ..self }
    }
}

/// A register as the clipboard holds it: whole lines end in a line break.
fn clip(register: &Register) -> String {
    if register.lines {
        format!("{}\n", register.text)
    } else {
        register.text.clone()
    }
}

fn repeated(text: &str, n: usize, between: &str) -> String {
    let n = n.min(MOST_TEXT / text.len().max(1) + 1);
    vec![text; n].join(between)
}

fn covers(outer: Span, inner: Span) -> bool {
    match (outer, inner) {
        (Span::Chars(a, b), Span::Chars(c, d)) => a <= c && d <= b,
        _ => {
            let ((a, b), (c, d)) = (outer.lines(), inner.lines());
            a <= c && d <= b
        }
    }
}

/// Every character of `text` as the reader counts them, as `c`.
fn cells_replaced(text: &str, c: char) -> String {
    std::iter::repeat_n(c, motions::Cells::new(text).count()).collect()
}

/// Capitals to small letters and the other way round.
fn flip(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_uppercase() {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
    }
    out
}

/// Whether `c` typed after `op` doubles it, as in `dd` and `guu`.
fn doubled(op: Op, c: char) -> bool {
    matches!(
        (op, c),
        (Op::Delete, 'd') | (Op::Change, 'c') | (Op::Yank, 'y') | (Op::Indent, '>') | (Op::Outdent, '<') | (Op::Lower, 'u') | (Op::Upper, 'U') | (Op::Flip, '~')
    )
}

/// The motion a key is by itself.
fn motion(key: Key, rows: bool, operator: bool) -> Option<Motion> {
    // An operator takes whole lines, however `j` moves.
    let rows = rows && !operator;
    let (up, down) = if rows { (Motion::RowUp, Motion::RowDown) } else { (Motion::Up, Motion::Down) };
    Some(match key {
        Key::Left => Motion::Left,
        Key::Right => Motion::Right,
        Key::Up => up,
        Key::Down => down,
        Key::Home => Motion::LineStart,
        Key::End => Motion::LineEnd,
        Key::Backspace => Motion::Back,
        Key::Enter => Motion::LineDown,
        Key::PageUp | Key::Ctrl('b') => Motion::Pages { half: false, down: false },
        Key::PageDown | Key::Ctrl('f') => Motion::Pages { half: false, down: true },
        Key::Ctrl('u') => Motion::Pages { half: true, down: false },
        Key::Ctrl('d') => Motion::Pages { half: true, down: true },
        Key::Ctrl('h') => Motion::Back,
        Key::Ctrl('n' | 'j') => down,
        Key::Ctrl('p') => up,
        Key::Char(c) => match c {
            'h' => Motion::Left,
            'l' => Motion::Right,
            'k' => up,
            'j' => down,
            ' ' => Motion::On,
            '0' => Motion::LineStart,
            '^' | '_' => Motion::FirstChar,
            '$' => Motion::LineEnd,
            '|' => Motion::Column,
            '+' => Motion::LineDown,
            '-' => Motion::LineUp,
            'w' | 'W' => Motion::Word { big: c == 'W' },
            'e' | 'E' => Motion::WordEnd { big: c == 'E' },
            'b' | 'B' => Motion::WordBack { big: c == 'B' },
            '(' | ')' => Motion::Sentence { down: c == ')' },
            '{' | '}' => Motion::Paragraph { down: c == '}' },
            'G' => Motion::Last,
            '%' => Motion::Match,
            ';' | ',' => Motion::FindAgain { back: c == ',' },
            'H' => Motion::ViewTop,
            'M' => Motion::ViewMiddle,
            'L' => Motion::ViewBottom,
            'n' | 'N' => Motion::Again { back: c == 'N' },
            '*' | '#' => Motion::WordHere { forward: c == '*', whole: true },
            _ => return None,
        },
        _ => return None,
    })
}

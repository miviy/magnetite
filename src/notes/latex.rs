//! LaTeX documents: styled source, the reading view, the section outline
//! and the toolbar's commands. As with Markdown, every source character
//! stays visible while editing, styled like the result: formatting commands
//! and braces fade back like Markdown's marks, section titles are set
//! larger, `\textbf{…}`, `\emph{…}`, `\texttt{…}`, math and link labels show
//! their effect, other commands are tinted and comments muted.
mod reading;

pub(crate) use reading::Reading;

use std::collections::HashMap;
use std::ops::Range;

use eframe::egui::{self, text::LayoutJob, Color32, FontId, TextFormat};

use super::lines::{self, line_span, newline_at, with_newlines, Edit};
use super::markdown::commands::{byte_at, byte_range, is_web_url, selection_after};
use super::markdown::{pairs, Paint, Style};
use crate::theme;

/// Sectioning commands: name, style level (see `Format::styles`) and outline rank.
const SECTIONS: [(&str, u8, u8); 6] = [
    ("part", 6, 1),
    ("chapter", 5, 2),
    ("section", 1, 3),
    ("subsection", 2, 4),
    ("subsubsection", 3, 5),
    ("paragraph", 4, 6),
];

/// Commands that make a line structure rather than text: a section style
/// leaves such lines alone.
const STRUCTURAL: [&str; 26] = [
    "begin", "end", "documentclass", "usepackage", "item", "label", "maketitle", "title", "author", "date",
    "newcommand", "renewcommand", "input", "include", "bibliography", "bibliographystyle", "tableofcontents",
    "hline", "centering", "caption", "includegraphics", "newpage", "clearpage", "appendix", "printbibliography",
    "addbibresource",
];

/// Environments whose contents are shown literally.
const VERBATIM: [&str; 3] = ["verbatim", "lstlisting", "minted"];

/// Commands whose argument is styled like their effect.
const STYLED: [(&str, Face); 6] = [
    ("textbf", Face { bold: true, italic: false, mono: false, link: false, heading: false }),
    ("textit", Face { bold: false, italic: true, mono: false, link: false, heading: false }),
    ("emph", Face { bold: false, italic: true, mono: false, link: false, heading: false }),
    ("textsl", Face { bold: false, italic: true, mono: false, link: false, heading: false }),
    ("texttt", Face { bold: false, italic: false, mono: true, link: false, heading: false }),
    ("underline", Face { bold: false, italic: false, mono: false, link: false, heading: false }),
];

pub(crate) const TABLE: &str =
    "\\begin{tabular}{lll}\n  Column 1 & Column 2 & Column 3 \\\\\n  \\hline\n   &  &  \\\\\n   &  &  \\\\\n\\end{tabular}";

/// Deeper nesting than this is shown as plain text.
const MAX_NESTING: u8 = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Face {
    bold: bool,
    italic: bool,
    mono: bool,
    /// A link's label: its text reads as a link.
    link: bool,
    /// A section title, in the headings font.
    heading: bool,
}

impl Face {
    fn with(self, other: Face) -> Face {
        Face {
            bold: self.bold || other.bold,
            italic: self.italic || other.italic,
            mono: self.mono || other.mono,
            link: self.link || other.link,
            heading: self.heading || other.heading,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ink {
    Body,
    Command,
    Marker,
    Comment,
    Link,
}

/// A sectioning command at the start of a line.
struct Section {
    level: u8,
    rank: u8,
    /// The command's name, without the backslash.
    name: Range<usize>,
    /// The title, between the braces.
    title: Range<usize>,
    /// From the backslash to the closing brace.
    command: Range<usize>,
}

fn section(line: &str) -> Option<Section> {
    let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = line[lead..].strip_prefix('\\')?;
    let len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
    let &(_, level, rank) = SECTIONS.iter().find(|(name, _, _)| *name == &rest[..len])?;
    let name = lead + 1..lead + 1 + len;
    let mut at = name.end;
    if line[at..].starts_with('*') {
        at += 1;
    }
    if line[at..].starts_with('[') {
        at += line[at..].find(']')? + 1;
    }
    if !line[at..].starts_with('{') {
        return None;
    }
    let close = *pairs(line, b'{', b'}').get(&at)?;
    Some(Section { level, rank, name, title: at + 1..close, command: lead..close + 1 })
}

/// The paragraph style of a line: a section's level, 0 for text.
pub(crate) fn section_level(line: &str) -> u8 {
    section(line).map_or(0, |s| s.level)
}

/// Whether a line is a section's heading.
pub(super) fn is_heading(line: &str) -> bool {
    section(line).is_some()
}

/// Whether a line ends the paragraph above it: a heading, a list item, a
/// blank line, or the first or last of an environment. Display math stays
/// in its paragraph.
pub(super) fn starts_block(line: &str) -> bool {
    let t = line.trim();
    let env = || ["\\begin{", "\\end{"].iter().find_map(|cmd| t.strip_prefix(cmd)?.split_once('}')).map(|(env, _)| env);
    t.is_empty() || t.starts_with("\\item") || is_heading(line) || env().is_some_and(|env| !MATH.contains(&env))
}

/// Readable text of LaTeX source: commands and braces dropped.
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.peek() {
                Some(n) if n.is_ascii_alphabetic() => {
                    while chars.next_if(char::is_ascii_alphabetic).is_some() {}
                }
                Some(_) => out.extend(chars.next()),
                None => {}
            },
            '{' | '}' => {}
            '~' => out.push(' '),
            c => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn escaped(s: &str, at: usize) -> bool {
    s.as_bytes()[..at].iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1
}

/// The first unescaped `%` of a line, which starts a comment.
fn comment_start(line: &str) -> Option<usize> {
    line.match_indices('%').map(|(i, _)| i).find(|&i| !escaped(line, i))
}

/// The verbatim environment a line opens, if any.
fn opens_verbatim(line: &str) -> Option<&'static str> {
    let code = &line[..comment_start(line).unwrap_or(line.len())];
    VERBATIM.into_iter().find(|env| code.contains(&format!("\\begin{{{env}}}")))
}

/// Environments of display math, which hold no prose.
const MATH: [&str; 11] = [
    "equation", "equation*", "align", "align*", "gather", "gather*", "multline", "multline*", "displaymath", "eqnarray",
    "eqnarray*",
];

/// Commands whose arguments name things (labels, references, packages,
/// files, sizes, colours) or hold code (`\texttt`, which the Code tool
/// writes) instead of prose. `begin` loses every argument that follows it,
/// the rest as many as [`required_args`] says.
const NAMING: [&str; 63] = [
    "begin", "end", "label", "ref", "eqref", "pageref", "autoref", "cref", "Cref", "nameref", "cite", "citep", "citet",
    "citeauthor", "citeyear", "nocite", "usepackage", "RequirePackage", "documentclass", "input", "include",
    "includegraphics", "bibliography", "bibliographystyle", "addbibresource", "url", "href", "newcommand",
    "renewcommand", "providecommand", "newenvironment", "renewenvironment", "def", "setlength", "addtolength",
    "setcounter", "vspace", "hspace", "textcolor", "color", "texttt", "addtocounter", "newcounter", "definecolor",
    "colorbox", "pagecolor", "pagestyle", "thispagestyle", "pagenumbering", "bibitem", "index", "hypersetup",
    "geometry", "graphicspath", "newtheorem", "theoremstyle", "fontsize", "rule", "cline", "multicolumn", "multirow",
    "addcontentsline", "phantom",
];

/// What a line of source leaves open for the next one, for [`prose`].
#[derive(Clone, Copy, Debug, PartialEq)]
enum Open {
    /// Math that this delimiter closes (`$`, `$$`, `\)` or `\]`).
    Math(&'static str),
    /// A math or verbatim environment, by name; whether it is verbatim
    /// (where `%` starts no comment); and whether the line ended with a
    /// bare `\end`, whose `{name}` may start the next line.
    Env { env: &'static str, verbatim: bool, ended: bool },
    /// The argument of a [`NAMING`] command: its brackets, how deep in them
    /// the line ended, and what comes after it (as for `Next`).
    Arg(u8, u8, usize, Args),
    /// A [`NAMING`] command whose arguments may go on at the next line.
    Next(Args),
    /// A `\begin` whose environment name is on a later line.
    Begin,
}

/// The arguments a [`NAMING`] command still takes, for [`skip_args`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct Args {
    /// Every bracketed argument that follows on the same line is the
    /// command's (`\begin`).
    every: bool,
    /// Required (`{…}`) arguments still to come, which may start on a
    /// later line: a definition's body after its name.
    required: u8,
}

/// Byte ranges of the prose on the lines of `text` that touch byte range
/// `bytes`: text outside commands, braces, math, comments and verbatim or
/// math environments, and outside the arguments of [`NAMING`] commands.
/// Spell checking reads only these. Lines above `bytes` are read too, for
/// the math, environments and arguments they leave open.
pub(crate) fn prose(text: &str, bytes: Range<usize>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    read(text, bytes, false, |part, _| out.push(part));
    out
}

/// How a piece of [`shown`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum As {
    /// As LaTeX: a `~` is a space.
    Text,
    /// Exactly as written.
    Literal,
    /// So too, and in a verbatim environment.
    Code,
}

/// Gives `emit` what [`prose`] finds and what it leaves out though a reader
/// sees it: code (`\texttt`, `\verb` and verbatim environments), addresses
/// (`\url`), escaped symbols (the `%` of `\%`), and the spaces that `~`
/// and `\ ` make.
pub(super) fn shown(text: &str, bytes: Range<usize>, emit: impl FnMut(Range<usize>, As)) {
    read(text, bytes, true, emit);
}

/// [`prose`], or with `all` [`shown`].
fn read(text: &str, bytes: Range<usize>, all: bool, mut emit: impl FnMut(Range<usize>, As)) {
    let mut open = None;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        let start = end;
        end += line.len();
        if start > bytes.end {
            break;
        }
        // Math and arguments never run past a paragraph: unclosed ones stop
        // here instead of hiding the rest of the document.
        if line.trim().is_empty() && matches!(open, Some(Open::Math(_) | Open::Arg(..) | Open::Next(_) | Open::Begin)) {
            open = None;
            continue;
        }
        let keep = end > bytes.start;
        open = read_line(line, open, all, |part, how| {
            if keep && part.start < part.end {
                emit(start + part.start..start + part.end, how);
            }
        });
    }
}

/// Where unescaped `mark` (a math delimiter) first appears in `line[from..to]`.
fn find_mark(line: &str, from: usize, to: usize, mark: &str) -> Option<usize> {
    line[from..to].match_indices(mark).map(|(n, _)| from + n).find(|&n| !escaped(line, n))
}

/// The math or verbatim environment that `\begin` names with the group at
/// byte `at` of `line[..end]`, and whether it is verbatim.
fn skipped_env(line: &str, at: usize, end: usize) -> Option<(&'static str, bool)> {
    let env = line.get(at..end)?.strip_prefix('{')?.split_once('}')?.0;
    MATH.into_iter().map(|m| (m, false)).chain(VERBATIM.into_iter().map(|v| (v, true))).find(|(e, _)| *e == env)
}

/// Skip a math or verbatim environment that `\begin` names at byte `at`
/// of `line[..end]`: `Some(Ok)` just past its end, `Some(Err)` when it runs
/// on past this line, `None` for any other environment.
fn skip_env(line: &str, at: usize, end: usize) -> Option<Result<usize, Open>> {
    let (env, verbatim) = skipped_env(line, at, end)?;
    Some(find_end(line, at, if verbatim { line.len() } else { end }, env, verbatim).map_err(|ended| Open::Env { env, verbatim, ended }))
}

/// The text of a verbatim environment on the line that opens it with the
/// `{name}` at byte `at`, from after its options up to `to`.
fn literal_start(line: &str, at: usize, env: &str, to: usize) -> usize {
    let mut from = at + env.len() + 2;
    let pairs: &[(u8, u8)] = match env {
        "verbatim" => &[],
        "minted" => &[(b'[', b']'), (b'{', b'}')],
        _ => &[(b'[', b']')],
    };
    for &pair in pairs {
        if from < to && line.as_bytes()[from] == pair.0 {
            from = close_group(line, from, to, pair, 0).unwrap_or(to);
        }
    }
    from
}

/// Just past `{env}` when it starts at byte `at` of `line[..to]`.
fn names_env(line: &str, at: usize, to: usize, env: &str) -> Option<usize> {
    line[at..to].strip_prefix('{')?.strip_prefix(env)?.starts_with('}').then_some(at + env.len() + 2)
}

/// Just past the first `\end{env}` in `line[from..to]`. In math TeX allows
/// spaces before the name, and a line break: `Err(true)` when a bare `\end`
/// ends the line, so its name may start the next one; `Err(false)` when
/// nothing closes here. Verbatim only ends at `\end{env}` written exactly.
fn find_end(line: &str, from: usize, to: usize, env: &str, verbatim: bool) -> Result<usize, bool> {
    let b = line.as_bytes();
    let mut at = from;
    while let Some(n) = line[at..to].find("\\end") {
        let cmd = at + n;
        at = cmd + 4;
        if escaped(line, cmd) {
            continue;
        }
        let name = if verbatim { at } else { at + b[at..to].iter().take_while(|c| matches!(c, b' ' | b'\t')).count() };
        if !verbatim && b[name..to].iter().all(u8::is_ascii_whitespace) {
            return Err(true);
        }
        if let Some(after) = names_env(line, name, to, env) {
            return Ok(after);
        }
    }
    Err(false)
}

/// Just past the bracket that brings the nesting of `open`/`close` back to
/// zero, scanning `line[from..to]` from `depth`; or the depth at `to`.
fn close_group(line: &str, from: usize, to: usize, (open, close): (u8, u8), mut depth: usize) -> Result<usize, usize> {
    for (i, &c) in line.as_bytes().iter().enumerate().take(to).skip(from) {
        if c == open && !escaped(line, i) {
            depth += 1;
        } else if c == close && !escaped(line, i) {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Ok(i + 1);
            }
        }
    }
    Err(depth)
}

/// Skip the bracketed arguments of a [`NAMING`] command from byte `i` of
/// `line[..end]`: optional ones (`[…]`), the required ones `args` still
/// takes, and with `every` all that follow. `Ok`: where prose goes on.
/// `Err`: what the line leaves open.
fn skip_args(line: &str, mut i: usize, end: usize, mut args: Args) -> Result<usize, Open> {
    let b = line.as_bytes();
    loop {
        // TeX skips spaces before an argument it still waits for.
        if args.required > 0 {
            i += b[i..end].iter().take_while(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n')).count();
            if i >= end {
                return Err(Open::Next(args));
            }
        }
        if i >= end || !matches!(b[i], b'[' | b'{') || (args.required == 0 && !args.every) {
            return Ok(i);
        }
        let pair = if b[i] == b'{' { (b'{', b'}') } else { (b'[', b']') };
        if b[i] == b'{' {
            args.required = args.required.saturating_sub(1);
        }
        match close_group(line, i, end, pair, 0) {
            Ok(after) => i = after,
            Err(depth) => return Err(Open::Arg(pair.0, pair.1, depth, args)),
        }
    }
}

/// What `\begin` takes: its environment's name, and every bracketed
/// argument after it (a table's columns, a theorem's title).
const BEGIN: Args = Args { every: true, required: 1 };

/// The [`NAMING`] commands that define commands and environments, or set a
/// length, whose first argument may be a bare command.
const DEFINES: [&str; 8] =
    ["newcommand", "renewcommand", "providecommand", "newenvironment", "renewenvironment", "def", "setlength", "addtolength"];

/// Skip what may come between a definition command and its bracketed
/// arguments, from byte `i` of `line[..end]`: the star of `\newcommand*`,
/// and a name written as a bare command (`\newcommand\foo`, `\def\foo`),
/// which counts as one of the `required` arguments. `\def`'s parameter
/// text (`#1#2`) goes too, up to its body. Returns where the rest begins.
fn defined_name(line: &str, mut i: usize, end: usize, def: bool, required: &mut u8) -> usize {
    let b = line.as_bytes();
    let spaces = |at: usize| at + b[at..end].iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
    i = spaces(i);
    if i < end && b[i] == b'*' {
        i = spaces(i + 1);
    }
    if i < end && b[i] == b'\\' {
        let letters = b[i + 1..end].iter().take_while(|c| c.is_ascii_alphabetic()).count();
        let n = if letters > 0 { letters } else { line[i + 1..end].chars().next().map_or(0, char::len_utf8) };
        i += 1 + n;
        *required = required.saturating_sub(1);
        if def {
            i += line[i..end].find('{').unwrap_or(end - i);
        }
    }
    i
}

/// How many required arguments [`NAMING`] command `name` takes that are no
/// prose: a definition's name and body (and an environment's end code), a
/// length's name and size, else the first one.
fn required_args(name: &str) -> u8 {
    match name {
        "newcommand" | "renewcommand" | "providecommand" | "def" | "setlength" | "addtolength" | "setcounter"
        | "addtocounter" | "newtheorem" | "fontsize" | "rule" | "multicolumn" | "multirow" => 2,
        "newenvironment" | "renewenvironment" | "definecolor" | "addcontentsline" => 3,
        _ => 1,
    }
}

/// How long the `\end{env}` of a verbatim environment is.
fn closer_len(env: &str) -> usize {
    "\\end{}".len() + env.len()
}

/// The literal text on the line that opens an environment named at byte
/// `at`, `skipped` as [`skip_env`] says. Empty for math.
fn literal_in(line: &str, at: usize, skipped: &Result<usize, Open>) -> Range<usize> {
    let Some((env, true)) = skipped_env(line, at, line.len()) else { return at..at };
    let to = skipped.as_ref().map_or(line.len(), |after| after - closer_len(env));
    literal_start(line, at, env, to)..to
}

/// What `\verb`, whose name ends at byte `at`, shows, when its literal
/// text ends at `end`: that text without its delimiters.
fn verb_text(line: &str, at: usize, end: usize) -> Range<usize> {
    let at = at + usize::from(line.as_bytes().get(at) == Some(&b'*'));
    let mark = line[at..end].chars().next();
    let from = at + mark.map_or(0, char::len_utf8);
    let closed = mark.is_some_and(|d| line[from..end].ends_with(d));
    from..end - if closed { from - at } else { 0 }
}

/// Just past the literal text of a `\verb` (or `\verb*`) whose name ends
/// at byte `at`: up to its delimiter's next appearance, else the line's end.
fn verb_end(line: &str, at: usize) -> usize {
    let at = at + usize::from(line.as_bytes().get(at) == Some(&b'*'));
    let Some(d) = line[at..].chars().next().filter(|c| !c.is_whitespace()) else { return at };
    let from = at + d.len_utf8();
    line[from..].find(d).map_or(line.len(), |n| from + n + d.len_utf8())
}

/// The first unescaped `%` at or after `from`, or the line's end.
fn comment_from(line: &str, from: usize) -> usize {
    line[from..].match_indices('%').map(|(n, _)| from + n).find(|&n| !escaped(line, n)).unwrap_or(line.len())
}

/// Gives `push` the prose of one line, or with `all` everything [`shown`]
/// finds in it (some ranges are empty). `open`: what an earlier line left
/// open. Returns what this line leaves open.
fn read_line(line: &str, open: Option<Open>, all: bool, mut push: impl FnMut(Range<usize>, As)) -> Option<Open> {
    let b = line.as_bytes();
    let code = comment_from(line, 0);
    let mut i = match open {
        None => 0,
        Some(Open::Math(close)) => match find_mark(line, 0, code, close) {
            Some(at) => at + close.len(),
            None => return open,
        },
        Some(Open::Env { env, verbatim, ended }) => {
            let to = if verbatim { line.len() } else { code };
            // The name of a bare `\end` that ended the line before.
            let from = if ended { b[..to].iter().take_while(|c| c.is_ascii_whitespace()).count() } else { 0 };
            if from >= to && ended {
                return open;
            }
            let found = match ended.then(|| names_env(line, from, to, env)).flatten() {
                Some(after) => Ok(after),
                None => find_end(line, from, to, env, verbatim),
            };
            if all && verbatim {
                push(0..found.map_or(line.len(), |after| after - closer_len(env)), As::Code);
            }
            match found {
                Ok(after) => after,
                Err(ended) => return Some(Open::Env { env, verbatim, ended }),
            }
        }
        Some(Open::Arg(o, c, depth, args)) => match close_group(line, 0, code, (o, c), depth) {
            Ok(after) => match skip_args(line, after, code, args) {
                Ok(after) => after,
                Err(open) => return Some(open),
            },
            Err(depth) => return Some(Open::Arg(o, c, depth, args)),
        },
        Some(Open::Next(args)) => match skip_args(line, 0, code, args) {
            Ok(after) => after,
            Err(open) => return Some(open),
        },
        Some(Open::Begin) => {
            let at = b[..code].iter().take_while(|c| c.is_ascii_whitespace()).count();
            if at >= code {
                return open;
            }
            let skipped = skip_env(line, at, code);
            if let Some((skipped, true)) = skipped.as_ref().zip(Some(all)) {
                push(literal_in(line, at, skipped), As::Code);
            }
            match skipped.unwrap_or_else(|| skip_args(line, at, code, BEGIN)) {
                Ok(after) => after,
                Err(open) => return Some(open),
            }
        }
    };
    // A comment can start after the end of a verbatim environment.
    let mut end = comment_from(line, i);
    let mut plain = i;
    while i < end {
        match b[i] {
            b'\\' => {
                push(plain..i, As::Text);
                let letters = b[i + 1..end].iter().take_while(|c| c.is_ascii_alphabetic()).count();
                if letters == 0 {
                    let closing = match b.get(i + 1) {
                        Some(b'(') => Some("\\)"),
                        Some(b'[') => Some("\\]"),
                        _ => None,
                    };
                    i = match closing {
                        // \( math \) and \[ math \], maybe ending on a later line.
                        Some(close) => match line[i + 2..end].find(close) {
                            Some(n) => i + 2 + n + 2,
                            None => return Some(Open::Math(close)),
                        },
                        // A line break, with the space it leaves (`\\*[2pt]`).
                        None if line[i + 1..end].starts_with('\\') => {
                            let at = i + 2 + usize::from(line[i + 2..end].starts_with('*'));
                            if line[at..end].starts_with('[') { close_group(line, at, end, (b'[', b']'), 0).unwrap_or(at) } else { at }
                        }
                        // Another control symbol, such as \%.
                        None => {
                            let after = (i + 1 + line[i + 1..end].chars().next().map_or(0, char::len_utf8)).min(end);
                            if all && matches!(b.get(i + 1), Some(b'&' | b'%' | b'$' | b'#' | b'_' | b'{' | b'}' | b' ')) {
                                push(i + 1..after, As::Literal);
                            }
                            after
                        }
                    };
                } else {
                    let name = &line[i + 1..i + 1 + letters];
                    i += 1 + letters;
                    if name == "verb" {
                        // Literal text, where `%` starts no comment either.
                        let from = i;
                        i = verb_end(line, i);
                        if all {
                            push(verb_text(line, from, i), As::Literal);
                        }
                        if i > end {
                            end = comment_from(line, i);
                        }
                        plain = i;
                        continue;
                    }
                    // TeX ignores spaces after a command's name.
                    let arg = i + b[i..end].iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
                    // An address is as literal, but for its braces.
                    if all && name == "url" && line[arg..end].starts_with('{') {
                        if let Ok(after) = close_group(line, arg, line.len(), (b'{', b'}'), 0) {
                            push(arg + 1..after - 1, As::Literal);
                            i = after;
                            if i > end {
                                end = comment_from(line, i);
                            }
                            plain = i;
                            continue;
                        }
                    }
                    // The environment's name may be on the next line.
                    if name == "begin" && b[arg..end].iter().all(u8::is_ascii_whitespace) {
                        return Some(Open::Begin);
                    }
                    // Math and verbatim environments hold no prose, up to their end.
                    if let Some(skipped) = (name == "begin").then(|| skip_env(line, arg, end)).flatten() {
                        if all {
                            push(literal_in(line, arg, &skipped), As::Code);
                        }
                        match skipped {
                            Ok(after) => i = after,
                            Err(open) => return Some(open),
                        }
                        // A `%` inside verbatim started no comment.
                        if i > end {
                            end = comment_from(line, i);
                        }
                    } else if NAMING.contains(&name) && !(all && name == "texttt") {
                        let every = name == "begin";
                        let mut required = required_args(name);
                        if DEFINES.contains(&name) {
                            i = defined_name(line, i, end, name == "def", &mut required);
                        } else if line[i..end].starts_with('*') {
                            i += 1;
                        }
                        match skip_args(line, i, end, Args { every, required }) {
                            Ok(after) => i = after,
                            Err(open) => return Some(open),
                        }
                    } else if all && line[i..end].starts_with('[') {
                        // A short title for the contents (`\section[Short]{…}`).
                        if let Some(after) = close_group(line, i, end, (b'[', b']'), 0).ok().filter(|&n| line[n..end].starts_with('{')) {
                            i = after;
                        }
                    }
                }
                plain = i;
            }
            b'$' if !escaped(line, i) => {
                push(plain..i, As::Text);
                let mark = if line[i..end].starts_with("$$") { "$$" } else { "$" };
                match find_mark(line, i + mark.len(), end, mark) {
                    Some(close) => i = close + mark.len(),
                    None => return Some(Open::Math(mark)),
                }
                plain = i;
            }
            b'{' | b'}' | b'&' | b'~' => {
                push(plain..i, As::Text);
                if all && b[i] == b'~' {
                    push(i..i + 1, As::Text);
                }
                i += 1;
                plain = i;
            }
            _ => i += line[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    push(plain..end, As::Text);
    None
}

/// Headings: (rank, title, char index of the line).
pub(crate) fn outline(text: &str) -> Vec<(u8, String, usize)> {
    let mut out = Vec::new();
    let mut verbatim: Option<&str> = None;
    let mut chars = 0;
    for line in text.split_inclusive('\n') {
        if let Some(env) = verbatim {
            if line.contains(&format!("\\end{{{env}}}")) {
                verbatim = None;
            }
        } else if let Some(s) = section(line) {
            let title = plain(&line[s.title.clone()]);
            if !title.is_empty() {
                out.push((s.rank, title, chars));
            }
        } else {
            verbatim = opens_verbatim(line);
        }
        chars += line.chars().count();
    }
    out
}

pub(crate) fn highlight(text: &str, style: Style, found: &[Range<usize>], active: Option<usize>) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.text.reserve(text.len());
    let mut out = Out { job: &mut job, paint: Paint::new(text, found, active, &style), style };
    let mut verbatim: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        if let Some(env) = verbatim {
            match line.find(&format!("\\end{{{env}}}")) {
                Some(end) => {
                    out.code(&line[..end]);
                    out.line(&line[end..], 1.0, Face::default());
                    verbatim = None;
                }
                None => out.code(line),
            }
            continue;
        }
        let (size, face) = match section(line).map(|s| s.level) {
            Some(5 | 6) => (1.55, Face { heading: true, ..Face::default() }),
            Some(1) => (1.3, Face { heading: true, ..Face::default() }),
            Some(2) => (1.15, Face { heading: true, ..Face::default() }),
            Some(_) => (1.0, Face { heading: true, ..Face::default() }),
            None => (1.0, Face::default()),
        };
        out.line(line, size, face);
        verbatim = opens_verbatim(line);
    }
    if text.is_empty() {
        out.span("", Ink::Body, Face::default(), 1.0);
    }
    job
}

struct Out<'a> {
    job: &'a mut LayoutJob,
    paint: Paint,
    style: Style,
}

impl Out<'_> {
    fn span(&mut self, s: &str, ink: Ink, face: Face, scale: f32) {
        let ink = if face.link && ink == Ink::Body { Ink::Link } else { ink };
        let size = self.style.size * scale;
        let font = if face.mono {
            FontId::monospace(size)
        } else if face.heading {
            // A section line, command and title, drawn like the headings it makes.
            theme::heading(size)
        } else if face.bold {
            theme::note_bold(size)
        } else {
            theme::note(size)
        };
        let format = TextFormat {
            font_id: font,
            color: match ink {
                Ink::Body => self.style.text,
                Ink::Command => self.style.accent,
                Ink::Marker | Ink::Comment => self.style.weak,
                Ink::Link => self.style.link,
            },
            italics: face.italic || ink == Ink::Comment,
            underline: if ink == Ink::Link { egui::Stroke::new(1.0, self.style.link) } else { egui::Stroke::NONE },
            background: if face.mono { self.style.code_bg } else { Color32::TRANSPARENT },
            ..Default::default()
        };
        self.paint.append(self.job, s, &format);
    }

    fn code(&mut self, s: &str) {
        self.span(s, Ink::Body, Face { mono: true, ..Face::default() }, 1.0);
    }

    fn line(&mut self, line: &str, scale: f32, face: Face) {
        let end = comment_start(line).unwrap_or(line.len());
        let mut braces = None;
        self.tokens(line, 0..end, face, scale, &mut braces, 0);
        if end < line.len() {
            self.span(&line[end..], Ink::Comment, Face::default(), scale);
        }
    }

    /// Style the command at `line[at..]` (with `letters` letters in its name)
    /// and the arguments that show its effect; returns where styling goes on.
    #[allow(clippy::too_many_arguments)]
    fn command(
        &mut self,
        line: &str,
        at: usize,
        letters: usize,
        end: usize,
        face: Face,
        scale: f32,
        braces: &mut Option<HashMap<usize, usize>>,
        depth: u8,
    ) -> usize {
        let name = &line[at + 1..at + 1 + letters];
        let mut i = at + 1 + letters;
        let bytes = line.as_bytes();
        // The argument starting at `from`, when it closes on this line.
        let argument = |from: usize, braces: &mut Option<HashMap<usize, usize>>| -> Option<usize> {
            if bytes.get(from) != Some(&b'{') {
                return None;
            }
            braces.get_or_insert_with(|| pairs(line, b'{', b'}')).get(&from).copied().filter(|&c| c < end)
        };
        let styled = STYLED.iter().find(|(n, _)| *n == name).map(|(_, f)| *f);
        let marks = styled.is_some() || SECTIONS.iter().any(|(n, _, _)| *n == name);
        match name {
            // Too deep: the rest stays plain text, never highlighted further.
            _ if depth >= MAX_NESTING => {
                self.span(&line[at..i], Ink::Command, face, scale);
                return i;
            }
            "begin" | "end" | "label" | "vspace" | "hspace" | "noindent" | "centering" | "newpage" | "clearpage"
            | "medskip" | "bigskip" | "smallskip" | "vfill" | "hfill" => {
                // Structure and layout recede: the command and its argument.
                let to = argument(i, braces).map_or(i, |c| c + 1);
                self.span(&line[at..to], Ink::Marker, face, scale);
                return to;
            }
            "href" | "url" => {
                let Some(close) = argument(i, braces) else {
                    self.span(&line[at..i], Ink::Command, face, scale);
                    return i;
                };
                let label = if name == "href" { argument(close + 1, braces) } else { None };
                match label {
                    Some(label_close) => {
                        // The address fades back; the label reads as a link.
                        self.span(&line[at..close + 2], Ink::Marker, face, scale);
                        self.tokens(line, close + 2..label_close, face.with(Face { link: true, ..Face::default() }), scale, braces, depth + 1);
                        self.span("}", Ink::Marker, face, scale);
                        return label_close + 1;
                    }
                    None => {
                        self.span(&line[at..i + 1], Ink::Marker, face, scale);
                        self.span(&line[i + 1..close], Ink::Link, face, scale);
                        self.span("}", Ink::Marker, face, scale);
                        return close + 1;
                    }
                }
            }
            _ => self.span(&line[at..i], if marks { Ink::Marker } else { Ink::Command }, face, scale),
        }
        // A section's or style's argument shows the effect, its braces faded.
        if let Some(extra) = styled.or(marks.then_some(Face::default())) {
            if line[i..].starts_with('*') && styled.is_none() {
                self.span("*", Ink::Marker, face, scale);
                i += 1;
            }
            if let Some(close) = argument(i, braces) {
                self.span("{", Ink::Marker, face, scale);
                self.tokens(line, i + 1..close, face.with(extra), scale, braces, depth + 1);
                self.span("}", Ink::Marker, face, scale);
                i = close + 1;
            }
        }
        i
    }

    /// Style `line[range]`, which holds no comment. `braces` pairs the line's
    /// braces, found once when a styled command first needs them.
    fn tokens(&mut self, line: &str, range: Range<usize>, face: Face, scale: f32, braces: &mut Option<HashMap<usize, usize>>, depth: u8) {
        let mut i = range.start;
        let mut plain = i;
        let bytes = line.as_bytes();
        macro_rules! flush {
            () => {
                if plain < i {
                    self.span(&line[plain..i], Ink::Body, face, scale);
                }
            };
        }
        while i < range.end {
            match bytes[i] {
                b'\\' => {
                    flush!();
                    let letters = bytes[i + 1..range.end].iter().take_while(|b| b.is_ascii_alphabetic()).count();
                    if letters == 0 {
                        // A control symbol such as \% or \\.
                        let len = 1 + line[i + 1..range.end].chars().next().map_or(0, char::len_utf8);
                        self.span(&line[i..i + len], Ink::Marker, face, scale);
                        i += len;
                    } else {
                        i = self.command(line, i, letters, range.end, face, scale, braces, depth);
                    }
                    plain = i;
                }
                b'$' => {
                    flush!();
                    let mark = if line[i..range.end].starts_with("$$") { "$$" } else { "$" };
                    let from = i + mark.len();
                    let close = line[from..range.end].match_indices(mark).map(|(n, _)| from + n).find(|&n| !escaped(line, n));
                    match close.filter(|_| depth < MAX_NESTING) {
                        Some(close) => {
                            self.span(mark, Ink::Marker, face, scale);
                            self.tokens(line, from..close, face.with(Face { italic: true, ..Face::default() }), scale, braces, depth + 1);
                            self.span(mark, Ink::Marker, face, scale);
                            i = close + mark.len();
                        }
                        None => {
                            self.span(mark, Ink::Body, face, scale);
                            i = from;
                        }
                    }
                    plain = i;
                }
                b'{' | b'}' => {
                    flush!();
                    self.span(&line[i..i + 1], Ink::Marker, face, scale);
                    i += 1;
                    plain = i;
                }
                _ => i += line[i..].chars().next().map_or(1, char::len_utf8),
            }
        }
        flush!();
    }
}

/// Make the lines the selection touches sections of `level` (0: text).
pub(crate) fn set_section(text: &mut String, selection: Range<usize>, level: u8) -> Range<usize> {
    let name = SECTIONS.iter().find(|(_, l, _)| *l == level).map(|(n, _, _)| *n);
    let r = byte_range(text, selection);
    let span = line_span(text, &r);
    if let Some(name) = name.filter(|_| text[span.clone()].trim().is_empty() && !text[span.clone()].contains('\n')) {
        // An empty line: start a section and type its title.
        let start = span.start + (span.len() - text[span.clone()].trim_start_matches([' ', '\t']).len());
        let open = format!("\\{name}{{");
        text.insert_str(start, &format!("{open}}}"));
        let at = text[..start + open.len()].chars().count();
        return at..at;
    }
    let mut edits = Vec::new();
    let mut at = span.start;
    for line in text[span.clone()].split('\n') {
        match (section(line), name) {
            (Some(s), Some(name)) => edits.push(Edit::replace(at + s.name.start, s.name.len(), name)),
            (Some(s), None) => {
                edits.push(Edit::replace(at + s.command.start, s.title.start - s.command.start, ""));
                edits.push(Edit::replace(at + s.title.end, 1, ""));
            }
            (None, Some(name)) => {
                // The title ends before a comment, and lines that hold no
                // text (comments, \begin, \item…) stay as they are.
                let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
                let code = &line[..comment_start(line).unwrap_or(line.len())];
                let end = code.trim_end_matches('\r').trim_end().len();
                if end > lead && !structural(&line[lead..end]) {
                    edits.push(Edit::insert(at + lead, &format!("\\{name}{{")));
                    edits.push(Edit::insert_after(at + end, "}"));
                }
            }
            _ => {}
        }
        at += line.len() + 1;
    }
    lines::apply(text, r, edits)
}

/// Whether text starts with a command that structures the document.
fn structural(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('\\') else { return false };
    let name = &rest[..rest.bytes().take_while(u8::is_ascii_alphabetic).count()];
    STRUCTURAL.contains(&name)
}

/// The web address of the `\href` or `\url` under the caret (anywhere on
/// the command, its address or its label), with LaTeX's escapes undone;
/// otherwise a bare address.
pub(crate) fn url_at(text: &str, cursor: usize) -> Option<String> {
    let pos = byte_at(text, cursor);
    let start = text[..pos].rfind('\n').map_or(0, |n| n + 1);
    let line = text[start..].split('\n').next()?;
    let at = pos - start;
    let code = &line[..comment_start(line).unwrap_or(line.len())];
    let mut braces = None;
    for (i, _) in code.match_indices('\\').filter(|(i, _)| !escaped(code, *i)) {
        let rest = &code[i + 1..];
        let name = &rest[..rest.bytes().take_while(u8::is_ascii_alphabetic).count()];
        let open = i + 1 + name.len();
        if !matches!(name, "href" | "url") || code.as_bytes().get(open) != Some(&b'{') {
            continue;
        }
        let braces = braces.get_or_insert_with(|| pairs(code, b'{', b'}'));
        let Some(&close) = braces.get(&open) else { continue };
        let mut end = close + 1;
        if name == "href" && code.as_bytes().get(end) == Some(&b'{') {
            end = braces.get(&end).map_or(end, |c| c + 1);
        }
        if (i..end).contains(&at) {
            let url = unescape(&code[open + 1..close]);
            return is_web_url(&url).then_some(url);
        }
    }
    lines::url_at(text, cursor)
}

/// Text with LaTeX's escaped punctuation (`\%`, `\#`, `\_`…) as written.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some(next) if c == '\\' && next.is_ascii_punctuation() => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

/// `%` and `#` end or break a command's argument unless escaped.
fn escape_url(url: &str) -> String {
    url.replace('%', "\\%").replace('#', "\\#")
}

/// A link with a label: what pasting an address over selected text makes.
pub(crate) fn href(label: &str, url: &str) -> String {
    format!("\\href{{{}}}{{{label}}}", escape_url(url))
}

/// `\href{url}{label}` for the selection, `\url{…}` for a selected address,
/// or a link to a pasted address.
pub(crate) fn insert_link(text: &mut String, selection: Range<usize>, pasted: Option<&str>) -> Range<usize> {
    let r = byte_range(text, selection);
    let label = &text[r.clone()];
    let (replacement, pick) = match pasted {
        Some(url) => {
            let s = href(label, url);
            let end = s.len();
            (s, end..end)
        }
        None if is_web_url(label) => {
            let s = format!("\\url{{{}}}", escape_url(label));
            let end = s.len();
            (s, end..end)
        }
        None => (format!("\\href{{url}}{{{label}}}"), 6..9),
    };
    let start = r.start;
    text.replace_range(r, &replacement);
    selection_after(text, start + pick.start..start + pick.end)
}

/// How lines go inside an environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Body {
    /// Indented, each one an `\item`.
    Items,
    Indented,
    /// Exactly as they are (verbatim).
    Literal,
}

/// Put the lines the selection touches in an environment. On an empty line,
/// start an empty one. The caret ends on the last line inside it.
pub(crate) fn wrap_environment(text: &mut String, selection: Range<usize>, env: &str, body_kind: Body) -> Range<usize> {
    let r = byte_range(text, selection);
    let span = line_span(text, &r);
    let lines: Vec<&str> = text[span.clone()].split('\n').collect();
    // The lines' own endings, else the one before them (the last line of a
    // file has none).
    let crlf = lines.iter().any(|l| l.ends_with('\r')) || text[..span.start].ends_with("\r\n");
    let last_cr = lines.last().is_some_and(|l| l.ends_with('\r'));
    let nl = if crlf { "\r\n" } else { "\n" };
    let base = {
        let first = lines.iter().find(|l| !l.trim().is_empty()).unwrap_or(&"");
        first[..first.len() - first.trim_start_matches([' ', '\t']).len()].to_owned()
    };
    let item = if body_kind == Body::Items { "\\item " } else { "" };
    let mut out = format!("{base}\\begin{{{env}}}");
    let literal = body_kind == Body::Literal;
    let mut body: Vec<&str> =
        lines.iter().map(|l| if literal { l.trim_end_matches('\r') } else { l.trim_end_matches('\r').trim() }).collect();
    if body.iter().all(|l| l.trim().is_empty()) {
        body = vec![""];
    }
    for line in &body {
        out.push_str(nl);
        if literal {
            out.push_str(line);
        } else if !line.is_empty() || body.len() == 1 {
            out.push_str(&format!("{base}  {item}{line}"));
        }
    }
    let caret = out.len();
    out.push_str(nl);
    out.push_str(&format!("{base}\\end{{{env}}}"));
    if last_cr {
        out.push('\r');
    }
    let start = span.start;
    text.replace_range(span, &out);
    let at = text[..start + caret].chars().count();
    at..at
}

/// A block of whole lines at the caret: on its own line, replacing an empty
/// one. The block is selected.
pub(crate) fn insert_lines(text: &mut String, selection: Range<usize>, block: &str) -> Range<usize> {
    let r = byte_range(text, selection);
    let span = line_span(text, &r);
    let line = &text[span.clone()];
    let nl = newline_at(text, span.start).unwrap_or("\n");
    let block = with_newlines(block, nl);
    let (at, inserted) = if line.trim().is_empty() {
        let keep_cr = usize::from(line.ends_with('\r'));
        text.replace_range(span.start..span.end - keep_cr, &block);
        (span.start, block.len())
    } else {
        let at = span.end - usize::from(line.ends_with('\r'));
        text.insert_str(at, &format!("{nl}{block}"));
        (at + nl.len(), block.len())
    };
    selection_after(text, at..at + inserted)
}

/// Enter in a list continues it with another `\item`; on an empty item it
/// leaves the list (see [`leave_list`]). Elsewhere the new line keeps the
/// indentation.
pub(crate) fn enter(text: &mut String, selection: Range<usize>, continue_lists: bool, before_edit: impl FnOnce(&str)) -> Option<Range<usize>> {
    let r = byte_range(text, selection.clone());
    if r.is_empty() && continue_lists {
        let start = text[..r.start].rfind('\n').map_or(0, |n| n + 1);
        let end = text[r.start..].find('\n').map_or(text.len(), |n| r.start + n);
        let line = &text[start..end];
        let content = line.trim_end_matches('\r');
        let lead = content.len() - content.trim_start_matches([' ', '\t']).len();
        let is_item = content[lead..].strip_prefix("\\item").is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphabetic()));
        if is_item && r.start >= start + lead + "\\item".len() && r.start <= start + content.len() {
            if content[lead + "\\item".len()..].trim().is_empty() {
                let len = content.len();
                let mut before = Some(before_edit);
                let mut edit = |original: &str| {
                    if let Some(f) = before.take() {
                        f(original);
                    }
                };
                if let Some(at) = leave_list(text, start, &mut edit) {
                    return Some(at..at);
                }
                // Not inside a list environment: just drop the marker.
                edit(text);
                text.replace_range(start + lead..start + len, "");
                let at = text[..start + lead].chars().count();
                return Some(at..at);
            }
            let crlf = line.ends_with('\r') || text[..start].ends_with("\r\n");
            let insertion = format!("{}{}\\item ", if crlf { "\r\n" } else { "\n" }, &content[..lead]);
            before_edit(text);
            text.insert_str(r.start, &insertion);
            let at = text[..r.start + insertion.len()].chars().count();
            return Some(at..at);
        }
    }
    lines::enter(text, selection, true, before_edit)
}

/// The list environments Enter continues and leaves.
const LISTS: [&str; 3] = ["itemize", "enumerate", "description"];

/// The list environment `\begin{…}` or `\end{…}` (as `which`) at the start
/// of `s`.
fn list_env<'a>(s: &'a str, which: &str) -> Option<&'a str> {
    let rest = s.strip_prefix('\\')?.strip_prefix(which)?.strip_prefix('{')?;
    let name = &rest[..rest.find('}')?];
    LISTS.contains(&name).then_some(name)
}

/// Enter on the empty `\item` line starting at byte `start` leaves the
/// innermost list around it, with the caret after the list: the item goes;
/// a list left with no items goes entirely; in the middle of a list, the
/// list ends there and starts again after the caret's new line. Returns the
/// caret (a char index), or `None` with the text untouched when the line is
/// in no list environment.
fn leave_list(text: &mut String, start: usize, before_edit: impl FnOnce(&str)) -> Option<usize> {
    // Lines as byte ranges, each without its "\n" (a "\r" stays).
    let mut lines: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        lines.push(at..at + line.len());
        at += line.len() + 1;
    }
    let ci = lines.iter().position(|l| l.start == start)?;
    let content = |i: usize| text[lines[i].clone()].trim_end_matches('\r');
    let indent = |i: usize| {
        let c = content(i);
        c[..c.len() - c.trim_start_matches([' ', '\t']).len()].to_owned()
    };
    // The innermost list environment still open above the line.
    let mut open: Vec<(&str, usize)> = Vec::new();
    for i in 0..ci {
        let line = content(i);
        let code = &line[..comment_start(line).unwrap_or(line.len())];
        for (k, _) in code.match_indices('\\') {
            if let Some(env) = list_env(&code[k..], "begin") {
                open.push((env, i));
            } else if let Some(env) = list_env(&code[k..], "end") {
                if open.last().is_some_and(|(e, _)| *e == env) {
                    open.pop();
                }
            }
        }
    }
    let (env, begin) = open.pop()?;
    let env = env.to_owned();
    let blank = |i: usize| content(i).trim().is_empty();
    let next = (ci + 1..lines.len()).find(|&i| !blank(i));
    let prev = (0..ci).rev().find(|&i| !blank(i));
    let ends_here = next.filter(|&i| list_env(content(i).trim_start(), "end") == Some(env.as_str()));
    let crlf = text[lines[ci].clone()].ends_with('\r') || text[..start].ends_with("\r\n");
    let nl = if crlf { "\r\n" } else { "\n" };
    let caret = match ends_here {
        // The only item: the empty list goes, the caret stays where it was.
        Some(end) if prev == Some(begin) => {
            let base = indent(begin);
            let range = lines[begin].start..lines[end].start + content(end).len();
            before_edit(text);
            text.replace_range(range, &base);
            lines[begin].start + base.len()
        }
        // The last item: it goes, and a new line follows the list.
        Some(end) => {
            let base = indent(end);
            let after_end = lines[end].start + content(end).len();
            let item = lines[ci].start..lines[ci].end + 1;
            before_edit(text);
            text.insert_str(after_end, &format!("{nl}{base}"));
            text.replace_range(item.clone(), "");
            after_end + nl.len() + base.len() - item.len()
        }
        // In the middle: the list ends here and goes on after the new line.
        None => {
            let base = indent(begin);
            let line = lines[ci].start..lines[ci].start + content(ci).len();
            let end = format!("{base}\\end{{{env}}}{nl}{base}");
            before_edit(text);
            text.replace_range(line.clone(), &format!("{end}{nl}{base}\\begin{{{env}}}"));
            line.start + end.len()
        }
    };
    Some(text[..caret].chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prose_of(text: &str) -> Vec<&str> {
        prose(text, 0..text.len()).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn prose_leaves_out_commands_math_and_names() {
        assert_eq!(prose_of("Some \\textbf{bold} text."), ["Some ", "bold", " text."]);
        assert_eq!(prose_of("See \\ref{fig:one} and \\cite[p.~2]{knuth}."), ["See ", " and ", "."]);
        assert_eq!(prose_of("Area $a = \\pi r^2$ here \\(x\\) and \\[y\\] done"), ["Area ", " here ", " and ", " done"]);
        assert_eq!(prose_of("\\begin{tabular}{lll} cell & cell"), [" cell ", " cell"]);
        assert_eq!(prose_of("text % a comment"), ["text "]);
        assert_eq!(prose_of("100\\% sure"), ["100", " sure"]);
        assert_eq!(prose_of("\\usepackage[utf8]{inputenc}"), Vec::<&str>::new());
    }

    #[test]
    fn prose_skips_verbatim_and_display_math() {
        let text = "a\n\\begin{verbatim}\nraw wrds\n\\end{verbatim}\nb\n\\begin{align}\nx &= y\n\\end{align}\nc";
        assert_eq!(prose_of(text).concat().split_whitespace().collect::<Vec<_>>(), ["a", "b", "c"]);
    }

    #[test]
    fn prose_resumes_after_environments_and_arguments() {
        let words = |text: &str| prose_of(text).concat().split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        // Prose after a closing \end on the same line.
        assert_eq!(words("\\begin{equation}\nx\n\\end{equation} after"), ["after"]);
        // A closer in a comment doesn't close math, but one in verbatim does.
        assert_eq!(words("\\begin{align}\n% \\end{align}\nwrd &= x\n\\end{align}\nok"), ["ok"]);
        assert_eq!(words("\\begin{verbatim}\n50% \\end{verbatim} after % note"), ["after"]);
        // An environment opened and closed on one line.
        assert_eq!(words("a \\begin{equation}wrd\\end{equation} b"), ["a", "b"]);
        // A definition's body over several lines.
        assert_eq!(words("\\newcommand{\\foo}{\nwrd\n} ok"), ["ok"]);
        // Spaces before a naming command's argument.
        assert_eq!(words("\\ref {wrd} and \\cite [p. 2] {key} ok"), ["and", "ok"]);
        // A definition's body starting on the next line, or its name split.
        assert_eq!(words("\\newcommand{\\foo}\n{wrd} ok"), ["ok"]);
        assert_eq!(words("\\newcommand{\\foo}[1]\n  {wrd #1}\nok"), ["ok"]);
        assert_eq!(words("\\newcommand{\\foo\n}{wrd} ok"), ["ok"]);
        // A finished definition takes no more: a group on the next line is prose.
        assert_eq!(words("\\newcommand{\\foo}{x}\n{ok}"), ["ok"]);
        // A blank line ends the wait.
        assert_eq!(words("\\newcommand{\\foo}\n\n{ok}"), ["ok"]);
        // Starred definitions, and names written as bare commands.
        assert_eq!(words("\\newcommand*{\\foo}{wrd} ok"), ["ok"]);
        assert_eq!(words("\\renewcommand *{\\foo}{wrd} ok"), ["ok"]);
        assert_eq!(words("\\newcommand\\foo[1]{wrd #1} ok"), ["ok"]);
        assert_eq!(words("\\def\\foo#1#2{wrd} ok"), ["ok"]);
        assert_eq!(words("\\def\\foo\n{wrd}\nok"), ["ok"]);
        assert_eq!(words("\\newenvironment{box}{wrd}{wrd} ok"), ["ok"]);
        // A definition ends with its body: a group after it is prose.
        assert_eq!(words("\\newcommand{\\foo}[1][x]{wrd} {ok}"), ["ok"]);
        assert_eq!(words("\\newenvironment{box}[1]{wrd}{wrd}{ok}"), ["ok"]);
        assert_eq!(words("\\begin{tabular}{ll}{wrd} ok"), ["ok"]);
        // An environment's name on the line after \begin.
        assert_eq!(words("a \\begin\n{equation}\nwrd\n\\end{equation} b"), ["a", "b"]);
        assert_eq!(words("\\begin % note\n  {verbatim}50% wrd\n\\end{verbatim} ok"), ["ok"]);
        assert_eq!(words("\\begin\n{equation}wrd\\end{equation} ok"), ["ok"]);
        assert_eq!(words("\\begin\n{itemize}[wrd] ok"), ["ok"]);
        assert_eq!(words("\\begin\n\n{ok}"), ["ok"]);
        // Spaces or a line break between \end and the environment's name.
        assert_eq!(words("\\begin{equation}\nwrd\n\\end {equation} ok"), ["ok"]);
        assert_eq!(words("\\begin{align}\nwrd\n\\end % note\n  {align}\nok"), ["ok"]);
        assert_eq!(words("\\begin{equation} wrd \\end\n{equation} ok"), ["ok"]);
        // Another command that starts with \end doesn't close; a different
        // name after a bare \end doesn't either.
        assert_eq!(words("\\begin{equation}\n\\endgroup wrd\n\\end\n{align} wrd\n\\end{equation} ok"), ["ok"]);
        // Verbatim ends only at its closer written exactly.
        assert_eq!(words("\\begin{verbatim}\n\\end {verbatim} wrd\n\\end{verbatim} ok"), ["ok"]);
    }

    #[test]
    fn prose_leaves_out_sizes_and_layout() {
        let words = |text: &str| prose_of(text).concat().split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(words("one \\\\[2pt] two \\\\*[1em] three \\\\[ four"), ["one", "two", "three", "[", "four"]);
        assert_eq!(words("a \\hspace*{1cm} b \\pagestyle{empty} c \\setlength\\parindent{0pt} d \\setcounter{page}{1}"), ["a", "b", "c", "d"]);
        assert_eq!(words("\\multicolumn{2}{c}{ok} & \\bibitem[Knu]{knuth} ok"), ["ok", "ok"]);
    }

    #[test]
    fn a_reader_sees_code_and_escaped_symbols() {
        let shown_in = |text: &str| {
            let mut out = Vec::new();
            shown(text, 0..text.len(), |part, _| out.push(&text[part]));
            out.concat()
        };
        assert_eq!(shown_in("Run \\texttt{git \\_x} \\& \\verb|50% {a}| or \\verb*+b+ % no"), "Run git _x & 50% {a} or b ");
        assert_eq!(shown_in("a~b\\ c 5\\% \\verb|open"), "a~b c 5% open");
        assert_eq!(shown_in("x\\begin{verbatim}a % b\n  \\c{d}\n\n\\end{verbatim}y"), "xa % b\n  \\c{d}\n\ny");
        assert_eq!(shown_in("\\begin{lstlisting}[language=C]\nint;\n\\end{lstlisting}"), "\nint;\n");
        assert_eq!(shown_in("\\begin{minted}[x]{rust}fn\\end{minted}"), "fn");
        assert_eq!(shown_in("\\begin\n{verbatim}x\\end{verbatim}"), "x");
        assert_eq!(shown_in("\\begin{align}\nx\n\\end{align}$y$"), "");
        assert_eq!(shown_in("\\section[Short]{Long} \\foo [kept]"), "Long  [kept]");
        assert_eq!(shown_in("\\url{https://a.b/~c%d&e} \\href{https://a.b}{here} \\url {x} % no"), "https://a.b/~c%d&e here x ");
        // No text, however broken, breaks it.
        let odd = "\\verb \\verb*|\\begin{minted}[{\u{e9}\\end{minted}\\\\[\\\n\\begin{verbatim}\u{e9}\\end{verbatim}~\\~\\";
        for (from, _) in odd.char_indices() {
            for (to, _) in odd[from..].char_indices() {
                shown(&odd[from..from + to], 0..to, |part, _| assert!(odd[from..].get(part).is_some()));
            }
        }
    }

    #[test]
    fn prose_skips_verb_text() {
        let words = |text: &str| prose_of(text).concat().split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        // A `%` inside \verb is literal; one after it starts a comment.
        assert_eq!(words("\\verb|50% wrd| ok % note"), ["ok"]);
        assert_eq!(words("a \\verb*+x y+ b"), ["a", "b"]);
        // An unclosed \verb runs to the line's end.
        assert_eq!(words("a \\verb|wrd\nb"), ["a", "b"]);
        // Many on one line, with a comment after them.
        assert_eq!(words("\\verb|x| a \\verb|%| b \\verb+y+ c % wrd"), ["a", "b", "c"]);
        // Code written with \texttt, as the Code tool does, even over lines.
        assert_eq!(words("Run \\texttt{git wrd} now \\emph{ok}"), ["Run", "now", "ok"]);
        assert_eq!(words("\\texttt{wrd\nwrd} ok"), ["ok"]);
    }

    #[test]
    fn prose_follows_math_across_lines() {
        let words = |text: &str| prose_of(text).concat().split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(words("a \\[ x +\ny = z \\] b\nc"), ["a", "b", "c"]);
        assert_eq!(words("a $$ x\ny $$ b"), ["a", "b"]);
        // The closing $ isn't read as an opener.
        assert_eq!(words("a $x\n+ y$ b $z$ c"), ["a", "b", "c"]);
        // Unclosed math ends with its paragraph.
        assert_eq!(words("a $x\n\nb"), ["a", "b"]);
        // Math opened above the lines asked for is followed from the top.
        let text = "a \\( x\ny \\) b";
        let second = text.find('y').unwrap();
        let shown: Vec<&str> = prose(text, second..text.len()).into_iter().map(|r| &text[r]).collect();
        assert_eq!(shown.concat().split_whitespace().collect::<Vec<_>>(), ["b"]);
    }

    fn style() -> Style {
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
            code: crate::notes::code::Look::plain(16.0),
        }
    }

    #[test]
    fn styled_source_keeps_every_character() {
        let text = "\\section*{Intro to $\\alpha$}\\label{s}\r\n\\textbf{bold \\emph{both}} 50\\% \\href{https://x.test}{the \\emph{site}} % note\n\\begin{verbatim}\n% not a comment {\n\\end{verbatim}\n$$x$$ $open";
        let job = highlight(text, style(), &super::super::markdown::matches(text, "BOTH"), Some(0));
        assert_eq!(job.text, text);
        let text_of = |pred: &dyn Fn(&TextFormat) -> bool| -> String {
            job.sections.iter().filter(|s| pred(&s.format)).map(|s| &text[s.byte_range.start.0..s.byte_range.end.0]).collect()
        };
        // Only commands without a visible effect stay tinted; formatting and
        // structure fade back like Markdown's marks.
        assert_eq!(text_of(&|f| f.color == Color32::BLUE), "\\alpha");
        assert_eq!(text_of(&|f| f.color == Color32::LIGHT_BLUE && f.underline != egui::Stroke::NONE), "the site");
        assert!(text_of(&|f| f.color == Color32::GRAY).contains("\\label{s}"));
        let faded = text_of(&|f| f.color == Color32::GRAY && !f.italics);
        assert!(faded.starts_with("\\section*{") && faded.contains("\\textbf{\\emph{}}") && faded.contains("\\begin{verbatim}"), "{faded}");
        assert!(text_of(&|f| f.italics && f.color == Color32::GRAY).starts_with("% note"));
        assert_eq!(text_of(&|f| f.background == Color32::GOLD), "both");
        assert_eq!(text_of(&|f| f.background == Color32::LIGHT_GRAY), "% not a comment {\n");
        // Deep or unbalanced nesting stays cheap and literal, and balanced
        // nesting far past the limit doesn't recurse past it.
        let deep = "\\textbf{".repeat(5000);
        assert_eq!(highlight(&deep, style(), &[], None).text, deep);
        let nested = "\\textbf{".repeat(20_000) + "x" + &"}".repeat(20_000);
        assert_eq!(highlight(&nested, style(), &[], None).text, nested);
    }

    #[test]
    fn outline_lists_sections_outside_verbatim_and_comments() {
        let text = "% \\section{Hidden}\n\\chapter{Start}\n  \\section[Short]{Long \\emph{title}~here}\n\\begin{verbatim}\n\\section{Code}\n\\end{verbatim}\n\\subsection*{Last}";
        let o = outline(text);
        let titles: Vec<(u8, &str)> = o.iter().map(|(r, t, _)| (*r, t.as_str())).collect();
        assert_eq!(titles, [(2, "Start"), (3, "Long title here"), (4, "Last")]);
        assert_eq!(o[1].2, text[..text.find("  \\section").unwrap()].chars().count());
    }

    #[test]
    fn section_style_changes_wraps_and_removes() {
        let mut s = "Intro\n\\section{Methods}\\label{m}".to_owned();
        let all = 0..s.chars().count();
        let sel = set_section(&mut s, all, 2);
        assert_eq!(s, "\\subsection{Intro}\n\\subsection{Methods}\\label{m}");
        set_section(&mut s, sel, 0);
        assert_eq!(s, "Intro\nMethods\\label{m}");
        // Structure and comments stay; a title ends before its comment.
        let doc = "\\documentclass{article}\n\\begin{document}\n% note\nIntro 50\\% % why\n  \\item x\n\\textbf{Key}";
        let mut s = doc.to_owned();
        let all = 0..s.chars().count();
        set_section(&mut s, all, 2);
        assert_eq!(
            s,
            "\\documentclass{article}\n\\begin{document}\n% note\n\\subsection{Intro 50\\%} % why\n  \\item x\n\\subsection{\\textbf{Key}}"
        );
        let mut empty = "  ".to_owned();
        assert_eq!(set_section(&mut empty, 2..2, 1), 11..11);
        assert_eq!(empty, "  \\section{}");
        assert_eq!(section_level("\\chapter*{X}"), 5);
        assert_eq!(section_level("\\section text"), 0);
    }

    #[test]
    fn lists_links_and_blocks() {
        let mut s = "milk\r\n\r\neggs\r\n".to_owned();
        let caret = wrap_environment(&mut s, 0..10, "itemize", Body::Items);
        assert_eq!(s, "\\begin{itemize}\r\n  \\item milk\r\n\r\n  \\item eggs\r\n\\end{itemize}\r\n");
        assert_eq!(&s[..caret.start], "\\begin{itemize}\r\n  \\item milk\r\n\r\n  \\item eggs");
        // The last line of a Windows file takes the line ending before it.
        let mut tail = "Intro\r\n".to_owned();
        wrap_environment(&mut tail, 7..7, "itemize", Body::Items);
        assert_eq!(tail, "Intro\r\n\\begin{itemize}\r\n  \\item \r\n\\end{itemize}");
        let mut empty = String::new();
        let caret = wrap_environment(&mut empty, 0..0, "enumerate", Body::Items);
        assert_eq!(empty, "\\begin{enumerate}\n  \\item \n\\end{enumerate}");
        assert_eq!(&empty[..caret.start], "\\begin{enumerate}\n  \\item ");

        let mut code = "  x = 1\n\ty".to_owned();
        let all = 0..code.chars().count();
        wrap_environment(&mut code, all, "verbatim", Body::Literal);
        assert_eq!(code, "  \\begin{verbatim}\n  x = 1\n\ty\n  \\end{verbatim}");

        let mut link = "CTAN".to_owned();
        let sel = insert_link(&mut link, 0..4, None);
        assert_eq!(link, "\\href{url}{CTAN}");
        assert_eq!(&link[sel], "url");
        let mut pasted = "100% docs".to_owned();
        insert_link(&mut pasted, 0..9, Some("https://e.test/#a"));
        assert_eq!(pasted, "\\href{https://e.test/\\#a}{100% docs}");
        // Clicking a link opens its address with the escapes undone.
        let doc = "See \\href{https://e.test/a\\%20b\\#s}{Example} or \\url{https://ctan.org/x\\_y} or https://bare.test % \\url{https://hidden.test}";
        let at = |needle: &str| doc[..doc.find(needle).unwrap()].chars().count() + 1;
        assert_eq!(url_at(doc, at("Example")).as_deref(), Some("https://e.test/a%20b#s"));
        assert_eq!(url_at(doc, at("20b")).as_deref(), Some("https://e.test/a%20b#s"));
        assert_eq!(url_at(doc, at("ctan")).as_deref(), Some("https://ctan.org/x_y"));
        assert_eq!(url_at(doc, at("bare")).as_deref(), Some("https://bare.test"));
        assert_eq!(url_at(doc, at("See")), None);
        let made = href("label", "https://e.test/100%#top");
        assert_eq!(url_at(&made, 2).as_deref(), Some("https://e.test/100%#top"), "what insert_link writes opens as it was");

        let mut doc = "text\nmore".to_owned();
        let sel = insert_lines(&mut doc, 2..2, TABLE);
        assert!(doc.starts_with("text\n\\begin{tabular}") && doc.ends_with("\\end{tabular}\nmore"));
        assert_eq!(sel.start, 5);
    }

    #[test]
    fn enter_continues_items_and_leaves_an_empty_one() {
        let mut s = "  \\item first".to_owned();
        let end = s.chars().count();
        let caret = enter(&mut s, end..end, true, |_| {}).unwrap();
        assert_eq!(s, "  \\item first\n  \\item ");
        let caret = enter(&mut s, caret, true, |_| {}).unwrap();
        assert_eq!(s, "  \\item first\n  ");
        assert_eq!(caret.start, s.chars().count());
        let mut other = "\\itemize".to_owned();
        assert_eq!(enter(&mut other, 8..8, true, |_| {}), None);
        // In an environment, an empty item leaves the list.
        let caret_after = |s: &str, needle: &str| s[..s.find(needle).unwrap() + needle.len()].chars().count();
        let mut last = "\\begin{itemize}\r\n  \\item a\r\n  \\item \r\n\\end{itemize}\r\nafter".to_owned();
        let at = caret_after(&last, "\\item \r");
        let caret = enter(&mut last, at - 1..at - 1, true, |_| {}).unwrap();
        assert_eq!(last, "\\begin{itemize}\r\n  \\item a\r\n\\end{itemize}\r\n\r\nafter");
        assert_eq!(caret.start, caret_after(&last, "\\end{itemize}\r\n"));
        let mut only = "Intro\n  \\begin{enumerate}\n    \\item \n  \\end{enumerate}\nmore".to_owned();
        let at = caret_after(&only, "\\item ");
        let caret = enter(&mut only, at..at, true, |_| {}).unwrap();
        assert_eq!(only, "Intro\n  \nmore");
        assert_eq!(caret.start, "Intro\n  ".chars().count());
        let mut middle = "\\begin{itemize}\n\\item a\n\\item \n\\item b\n\\end{itemize}".to_owned();
        let at = caret_after(&middle, "\\item a\n\\item ");
        let caret = enter(&mut middle, at..at, true, |_| {}).unwrap();
        assert_eq!(middle, "\\begin{itemize}\n\\item a\n\\end{itemize}\n\n\\begin{itemize}\n\\item b\n\\end{itemize}");
        assert_eq!(caret.start, caret_after(&middle, "\\end{itemize}\n"));
    }
}

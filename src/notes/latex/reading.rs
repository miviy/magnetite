//! The reading view of a LaTeX document: its text set like a page by the
//! Markdown reader. The LaTeX is turned into the Markdown that reader draws:
//! sections become headings, lists lists, tables tables, `\textbf` bold,
//! math equations (readable symbols where one can't be drawn), and paragraphs
//! flow as one. The preamble, comments and layout commands are left out.
//! Typesetting proper (numbering, references) needs TeX; this is a faithful sketch, cheap to
//! build and never written anywhere.

use super::{comment_start, escaped, section, structural, VERBATIM};
use crate::notes::markdown::commands::is_web_url;
use crate::notes::markdown::pairs;
use crate::notes::math::{self, dollars};

/// A LaTeX document as the Markdown reader shows it.
pub(crate) struct Reading {
    pub(crate) markdown: String,
    /// The source line each line of `markdown` comes from (never decreasing).
    lines: Vec<usize>,
}

impl Reading {
    pub(crate) fn new(source: &str) -> Self {
        let mut b = Builder::default();
        b.document(source);
        Reading { markdown: b.out, lines: b.lines }
    }

    /// Where the source's char `at` is shown, as a char index of `markdown`.
    pub(crate) fn position(&self, source: &str, at: usize) -> usize {
        let line = source.chars().take(at).filter(|c| *c == '\n').count();
        let shown = self.lines.partition_point(|&l| l <= line).saturating_sub(1);
        self.markdown.split_inclusive('\n').take(shown).map(|l| l.chars().count()).sum()
    }
}

/// Environments that change how the lines inside them read.
enum Env {
    List { numbered: bool, next: usize },
    Description,
    Quote,
    Other,
}

/// Display math: one line shown per row.
const MATH: [&str; 11] =
    ["equation", "equation*", "align", "align*", "gather", "gather*", "multline", "multline*", "displaymath", "eqnarray", "eqnarray*"];
const TABLES: [&str; 4] = ["tabular", "tabular*", "tabularx", "array"];
/// Commands that only lay the page out: left out, with their argument.
const LAYOUT: [&str; 17] = [
    "noindent", "centering", "raggedright", "raggedleft", "medskip", "bigskip", "smallskip", "vspace", "hspace",
    "newpage", "clearpage", "label", "vfill", "hfill", "par", "index", "phantomsection",
];
/// Greek letters and the symbols every text font has.
const SYMBOLS: [(&str, &str); 48] = [
    ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("epsilon", "ε"), ("varepsilon", "ε"),
    ("zeta", "ζ"), ("eta", "η"), ("theta", "θ"), ("iota", "ι"), ("kappa", "κ"), ("lambda", "λ"), ("mu", "μ"),
    ("nu", "ν"), ("xi", "ξ"), ("pi", "π"), ("rho", "ρ"), ("sigma", "σ"), ("tau", "τ"), ("phi", "φ"),
    ("varphi", "φ"), ("chi", "χ"), ("psi", "ψ"), ("omega", "ω"), ("Gamma", "Γ"), ("Delta", "Δ"),
    ("Theta", "Θ"), ("Lambda", "Λ"), ("Pi", "Π"), ("Sigma", "Σ"), ("Phi", "Φ"), ("Psi", "Ψ"), ("Omega", "Ω"),
    ("times", "×"), ("cdot", "·"), ("pm", "±"), ("div", "÷"), ("leq", "≤"), ("le", "≤"), ("geq", "≥"),
    ("ge", "≥"), ("neq", "≠"), ("ne", "≠"), ("approx", "≈"), ("infty", "∞"), ("to", "→"), ("rightarrow", "→"),
    ("sum", "∑"),
];
const MORE_SYMBOLS: [(&str, &str); 8] = [
    ("int", "∫"), ("partial", "∂"), ("leftarrow", "←"), ("Rightarrow", "⇒"), ("degree", "°"), ("ldots", "…"),
    ("dots", "…"), ("cdots", "…"),
];
/// Deeper nesting than this is shown as its text.
const MAX_DEPTH: u8 = 12;

#[derive(Default)]
struct Builder {
    out: String,
    lines: Vec<usize>,
    para: String,
    prefix: String,
    para_line: usize,
    envs: Vec<Env>,
    title: Option<String>,
    author: Option<String>,
    date: Option<String>,
    /// A table or display math being collected: its environment, first line and text.
    block: Option<(&'static str, usize, String)>,
    verbatim: Option<&'static str>,
    /// How deep the pieces of the current line are read.
    depth: u32,
}

impl Builder {
    fn document(&mut self, source: &str) {
        let mut body = !source.contains("\\begin{document}");
        for (n, raw) in source.lines().enumerate() {
            if self.verbatim.is_some() {
                self.verbatim_text(raw.trim_end_matches('\r'), n);
                continue;
            }
            let code = &raw[..comment_start(raw).unwrap_or(raw.len())];
            let t = code.trim();
            if let Some((name, arg)) = command_with_argument(t) {
                if matches!(name, "title" | "author" | "date") {
                    let text = Some(inline(arg));
                    match name {
                        "title" => self.title = text,
                        "author" => self.author = text,
                        _ => self.date = text,
                    }
                    continue;
                }
            }
            if !body {
                body = t.starts_with("\\begin{document}");
                continue;
            }
            if t.starts_with("\\end{document}") {
                break;
            }
            self.line(t, raw.trim().is_empty(), n);
        }
        self.flush();
        self.finish_block();
    }

    /// Read one line (or the rest of one). Lines split at environment
    /// commands read their pieces in turn; past `MAX_DEPTH` pieces the rest
    /// of a line is read as text, so a pathological line stays cheap.
    fn line(&mut self, t: &str, blank: bool, n: usize) {
        if self.depth >= u32::from(MAX_DEPTH) * 8 {
            self.text(t, n);
            return;
        }
        self.depth += 1;
        self.line_inner(t, blank, n);
        self.depth -= 1;
    }

    fn line_inner(&mut self, t: &str, blank: bool, n: usize) {
        if let Some((env, _, text)) = self.block.as_mut() {
            // A table or display math ends at its closing command, wherever
            // it is on the line; what follows it is read as usual.
            let close = if *env == "\\[" { "\\]".to_owned() } else { format!("\\end{{{env}}}") };
            match t.find(&close) {
                Some(at) => {
                    text.push_str(&t[..at]);
                    text.push(' ');
                    self.finish_block();
                    let rest = t[at + close.len()..].trim();
                    if !rest.is_empty() {
                        self.line(rest, false, n);
                    }
                }
                None => {
                    text.push_str(t);
                    text.push(' ');
                }
            }
            return;
        }
        // An environment that begins or ends inside the line: the text
        // before it, then the rest.
        if let Some(at) = environment_at(t).filter(|&at| at > 0) {
            let (before, rest) = t.split_at(at);
            self.line(before.trim_end(), false, n);
            self.line(rest, false, n);
            return;
        }
        if t.is_empty() {
            if blank {
                self.blank();
            }
            return;
        }
        if let Some(env) = environment(t, "begin") {
            let rest = skip_arguments(env, &t["\\begin{".len() + env.len() + 1..]);
            self.begin(env, n);
            // Text on the same line goes inside the environment.
            if self.verbatim.is_some() {
                if !rest.is_empty() {
                    self.verbatim_text(rest, n);
                }
            } else if !rest.trim().is_empty() {
                self.line(rest.trim(), false, n);
            }
            return;
        }
        if let Some(env) = environment(t, "end") {
            self.envs.pop();
            // A list that ends inside another goes on without a gap.
            if self.in_list() { self.flush() } else { self.blank() }
            let rest = t["\\end{".len() + env.len() + 1..].trim();
            if !rest.is_empty() {
                self.line(rest, false, n);
            }
            return;
        }
        if let Some(math) = t.strip_prefix("\\[") {
            self.flush();
            match math.find("\\]") {
                Some(end) => self.math_block("\\[", &math[..end], n),
                None => self.block = Some(("\\[", n, math.to_owned())),
            }
            return;
        }
        if let Some(s) = section(t) {
            self.flush();
            let hashes = match s.rank {
                1 | 2 => "#",
                3 => "##",
                4 => "###",
                5 => "####",
                _ => "#####",
            };
            self.emit(&format!("{hashes} {}", inline(&t[s.title.clone()])), n);
            let rest = strip_layout(&t[s.command.end..]);
            if !rest.is_empty() {
                self.text(rest, n);
            }
            return;
        }
        if t.starts_with("\\maketitle") {
            self.flush();
            if let Some(title) = self.title.clone() {
                self.emit(&format!("# {title}"), n);
            }
            let byline: Vec<String> = [self.author.clone(), self.date.clone()].into_iter().flatten().filter(|s| !s.is_empty()).collect();
            if !byline.is_empty() {
                self.emit(&format!("*{}*", byline.join(" \u{b7} ")), n);
            }
            self.blank();
            return;
        }
        if let Some(rest) = t.strip_prefix("\\item").filter(|r| !r.starts_with(|c: char| c.is_ascii_alphabetic())) {
            self.item(rest, n);
            return;
        }
        if let Some((name, arg)) = command_with_argument(t) {
            match name {
                "caption" => {
                    self.flush();
                    self.emit(&format!("{}*{}*", self.quote_prefix(), inline(arg)), n);
                    return;
                }
                "includegraphics" => {
                    self.flush();
                    self.emit(&format!("{}*Image: {}*", self.quote_prefix(), escape_text(arg)), n);
                    return;
                }
                _ => {}
            }
        }
        if t.starts_with("\\hrule") || t.starts_with("\\rule") {
            self.flush();
            self.emit("---", n);
            return;
        }
        let rest = strip_layout(t);
        if rest.is_empty() || structural(rest) {
            return;
        }
        self.text(rest, n);
    }

    fn begin(&mut self, env: &str, n: usize) {
        // A list inside a list follows its item directly; anything else
        // stands apart from the text before it.
        let nested = matches!(env, "itemize" | "enumerate" | "description") && self.in_list();
        if nested { self.flush() } else { self.blank() }
        if let Some(v) = VERBATIM.iter().find(|v| **v == env) {
            self.emit("~~~~~~", n);
            self.verbatim = Some(v);
            return;
        }
        if let Some(m) = MATH.iter().chain(TABLES.iter()).find(|m| **m == env) {
            self.block = Some((m, n, String::new()));
            return;
        }
        if env == "abstract" {
            self.emit("**Abstract**", n);
        }
        self.envs.push(match env {
            "itemize" => Env::List { numbered: false, next: 1 },
            "enumerate" => Env::List { numbered: true, next: 1 },
            "description" => Env::Description,
            "quote" | "quotation" | "verse" => Env::Quote,
            _ => Env::Other,
        });
    }

    /// A line inside a verbatim environment, which may close it.
    fn verbatim_text(&mut self, raw: &str, n: usize) {
        let Some(env) = self.verbatim else { return };
        let close = format!("\\end{{{env}}}");
        match raw.find(&close) {
            Some(at) => {
                if !raw[..at].trim().is_empty() {
                    self.emit(&raw[..at], n);
                }
                self.emit("~~~~~~", n);
                self.verbatim = None;
                let rest = raw[at + close.len()..].trim();
                if !rest.is_empty() {
                    self.line(rest, false, n);
                }
            }
            None => self.emit(raw, n),
        }
    }

    fn item(&mut self, rest: &str, n: usize) {
        self.flush();
        let (label, rest) = match rest.trim_start().strip_prefix('[').and_then(|r| r.find(']').map(|i| (&r[..i], &r[i + 1..]))) {
            Some((label, rest)) => (Some(label), rest),
            None => (None, rest),
        };
        let depth = self.envs.iter().filter(|e| matches!(e, Env::List { .. } | Env::Description)).count();
        let indent = "  ".repeat(depth.saturating_sub(1));
        let marker = match self.envs.iter_mut().rev().find(|e| matches!(e, Env::List { .. } | Env::Description)) {
            Some(Env::List { numbered: true, next }) => {
                *next += 1;
                format!("{}. ", *next - 1)
            }
            _ => "- ".to_owned(),
        };
        self.prefix = format!("{}{indent}{marker}", self.quote_prefix());
        self.para_line = n;
        if let Some(label) = label.map(inline).filter(|l| !l.is_empty()) {
            self.para = format!("**{label}** ");
        }
        let rest = strip_layout(rest.trim());
        if !rest.is_empty() {
            self.para.push_str(&collapse_spaces(&inline(rest)));
        }
    }

    fn text(&mut self, t: &str, n: usize) {
        if self.para.is_empty() {
            self.para_line = n;
            if self.prefix.is_empty() {
                self.prefix = self.quote_prefix();
            }
        } else if !self.para.ends_with([' ', '\n']) {
            self.para.push(' ');
        }
        self.para.push_str(&collapse_spaces(&inline(t)));
    }

    fn in_list(&self) -> bool {
        self.envs.iter().any(|e| matches!(e, Env::List { .. } | Env::Description))
    }

    fn quote_prefix(&self) -> String {
        "> ".repeat(self.envs.iter().filter(|e| matches!(e, Env::Quote)).count())
    }

    fn emit(&mut self, line: &str, n: usize) {
        self.out.push_str(line);
        self.out.push('\n');
        self.lines.push(n);
    }

    fn blank(&mut self) {
        self.flush();
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.emit("", self.lines.last().copied().unwrap_or(0));
        }
    }

    /// End the paragraph being collected. A line break (`\\`) in it starts a
    /// new line under the same quote marks.
    fn flush(&mut self) {
        let para = std::mem::take(&mut self.para);
        let prefix = std::mem::take(&mut self.prefix);
        let para = para.trim();
        if para.is_empty() {
            return;
        }
        let quote = self.quote_prefix();
        for (i, part) in para.split('\n').map(str::trim).filter(|p| !p.is_empty()).enumerate() {
            let lead = if i == 0 { prefix.as_str() } else { quote.as_str() };
            let line = format!("{lead}{}", guard_start(part));
            self.emit(&line, self.para_line);
        }
    }

    fn finish_block(&mut self) {
        let Some((env, n, text)) = self.block.take() else { return };
        if TABLES.contains(&env) {
            self.table(&text, n);
        } else {
            self.math_block(env, &text, n);
        }
        self.blank();
    }

    /// Display math as an equation, or as readable rows.
    fn math_block(&mut self, env: &str, text: &str, n: usize) {
        let name = env.trim_end_matches('*');
        let tex = match name {
            "align" | "eqnarray" => format!("\\begin{{aligned}}{text}\\end{{aligned}}"),
            "gather" | "multline" => format!("\\begin{{gathered}}{text}\\end{{gathered}}"),
            _ => text.to_owned(),
        };
        match equation(&tex, true) {
            Some(shown) => self.emit(&format!("{}{shown}", self.quote_prefix()), n),
            None => self.math_rows(text, n),
        }
    }

    /// Display math, one italic line per row.
    fn math_rows(&mut self, text: &str, n: usize) {
        let prefix = self.quote_prefix();
        for row in split_unescaped(text, "\\\\") {
            let shown = math(&row.replace('&', " "));
            let shown = shown.trim();
            if !shown.is_empty() {
                self.emit(&format!("{prefix}*{shown}*"), n);
            }
        }
    }

    fn table(&mut self, text: &str, n: usize) {
        let rows: Vec<Vec<String>> = split_unescaped(text, "\\\\")
            .into_iter()
            .map(|row| {
                let row = ["\\hline", "\\toprule", "\\midrule", "\\bottomrule"].iter().fold(row, |r, rule| r.replace(rule, ""));
                let row = strip_command(&row, "cline");
                split_unescaped(&row, "&").iter().map(|cell| inline(cell.trim())).collect::<Vec<String>>()
            })
            .filter(|cells: &Vec<String>| cells.iter().any(|c| !c.is_empty()))
            .collect();
        let Some(cols) = rows.iter().map(Vec::len).max() else { return };
        for (i, row) in rows.iter().enumerate() {
            let cells: Vec<&str> = (0..cols).map(|c| row.get(c).map_or("", String::as_str)).collect();
            self.emit(&format!("| {} |", cells.join(" | ")), n);
            if i == 0 {
                self.emit(&format!("|{}", " --- |".repeat(cols)), n);
            }
        }
    }
}

/// `\begin{name}` or `\end{name}` at the start of `t`: the name.
fn environment<'a>(t: &'a str, which: &str) -> Option<&'a str> {
    let rest = t.strip_prefix('\\')?.strip_prefix(which)?.strip_prefix('{')?;
    Some(&rest[..rest.find('}')?])
}

/// Where the first `\begin{…}` or `\end{…}` in `t` starts.
fn environment_at(t: &str) -> Option<usize> {
    t.match_indices('\\').map(|(i, _)| i).find(|&i| !escaped(t, i) && (t[i..].starts_with("\\begin{") || t[i..].starts_with("\\end{")))
}

/// The text after an environment's opening arguments: optional `[…]`, and
/// the `{…}` arguments of the environments that take them (a table's
/// column layout, minted's language).
fn skip_arguments<'a>(env: &str, mut rest: &'a str) -> &'a str {
    let braced = match env {
        "tabular" | "array" | "minted" => 1,
        "tabular*" | "tabularx" => 2,
        _ => 0,
    };
    let mut taken = 0;
    loop {
        let t = rest.trim_start();
        if t.starts_with('[') {
            match t.find(']') {
                Some(close) => rest = &t[close + 1..],
                None => return rest,
            }
        } else if t.starts_with('{') && taken < braced {
            match pairs(t, b'{', b'}').get(&0) {
                Some(&close) => {
                    rest = &t[close + 1..];
                    taken += 1;
                }
                None => return rest,
            }
        } else {
            return rest;
        }
    }
}

/// `\name{argument}` at the start of `t`, with optional `*` and `[...]`.
fn command_with_argument(t: &str) -> Option<(&str, &str)> {
    let rest = t.strip_prefix('\\')?;
    let len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
    let (name, mut at) = (&rest[..len], 1 + len);
    if t[at..].starts_with('*') {
        at += 1;
    }
    if t[at..].starts_with('[') {
        at += t[at..].find(']')? + 1;
    }
    if !t[at..].starts_with('{') {
        return None;
    }
    let close = *pairs(t, b'{', b'}').get(&at)?;
    Some((name, &t[at + 1..close]))
}

/// `t` without the layout commands (and their arguments) it starts with.
fn strip_layout(mut t: &str) -> &str {
    loop {
        t = t.trim_start();
        let Some(rest) = t.strip_prefix('\\') else { return t };
        let len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        if !LAYOUT.contains(&&rest[..len]) {
            return t;
        }
        let mut at = 1 + len;
        if t[at..].starts_with('*') {
            at += 1;
        }
        if t[at..].starts_with('{') {
            match pairs(t, b'{', b'}').get(&at) {
                Some(&close) => at = close + 1,
                None => return t,
            }
        }
        t = &t[at..];
    }
}

/// `s` without any `\name{…}`.
fn strip_command(s: &str, name: &str) -> String {
    let mut out = s.to_owned();
    let mark = format!("\\{name}{{");
    while let Some(at) = out.find(&mark) {
        let open = at + mark.len() - 1;
        let close = pairs(&out, b'{', b'}').get(&open).copied().unwrap_or(out.len() - 1);
        out.replace_range(at..=close, "");
    }
    out
}

/// Runs of spaces as one (left where commands were dropped).
fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !(c == ' ' && out.ends_with(' ')) {
            out.push(c);
        }
    }
    out
}

/// Split at unescaped occurrences of `sep`.
fn split_unescaped(s: &str, sep: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut from = 0;
    let mut search = 0;
    while let Some(i) = s[search..].find(sep).map(|i| search + i) {
        // "\\" itself is an escaped backslash pair; anything else needs an even run before it.
        if sep != "\\\\" && escaped(s, i) {
            search = i + sep.len();
            continue;
        }
        parts.push(s[from..i].to_owned());
        from = i + sep.len();
        search = from;
    }
    parts.push(s[from..].to_owned());
    parts
}

/// Markdown's own marks in text, escaped so they read as written.
fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '#' | '|' | '~' | '=' | '<' | '>') || (c == '$' && dollars::enabled()) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A paragraph that would start a list or quote in Markdown starts as text.
fn guard_start(s: &str) -> std::borrow::Cow<'_, str> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if s.starts_with(['-', '+']) {
        format!("\\{s}").into()
    } else if digits > 0 && s[digits..].starts_with(['.', ')']) {
        format!("{}\\{}", &s[..digits], &s[digits..]).into()
    } else {
        s.into()
    }
}

/// `marker` around `inner`, outside its surrounding spaces (Markdown pairs
/// emphasis only around text).
fn wrap(out: &mut String, marker: &str, inner: &str) {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        out.push_str(inner);
        return;
    }
    let lead = &inner[..inner.len() - inner.trim_start().len()];
    let trail = &inner[inner.trim_end().len()..];
    out.push_str(lead);
    out.push_str(marker);
    out.push_str(trimmed);
    out.push_str(marker);
    out.push_str(trail);
}

/// Inline LaTeX as Markdown.
fn inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let braces = pairs(s, b'{', b'}');
    convert(s, 0..s.len(), &braces, false, 0, &mut out);
    out
}

/// `tex` as an equation of a note, if notes have them and it can be drawn. A
/// table's cell can have it too.
fn equation(tex: &str, display: bool) -> Option<String> {
    if !dollars::enabled() {
        return None;
    }
    let mut out = String::with_capacity(tex.len() + 16);
    let mut chars = tex.chars();
    while let Some(c) = chars.next() {
        match c {
            // `\\|` ends a row before a bar.
            '\\' => match chars.next() {
                Some('|') => out.push_str("\\Vert "),
                next => out.extend([Some(c), next].into_iter().flatten()),
            },
            '|' => out.push_str("\\vert "),
            // Around math in `\text{…}`.
            '$' => {}
            c => out.push(c),
        }
    }
    let tex = dollars::tidy(&out);
    // Whatever is beside it.
    let beside = Some('a').filter(|_| !display);
    (!tex.is_empty() && math::problem(&tex).is_none()).then(|| dollars::write(&tex, display, beside, beside))
}

/// Math as readable text: symbols for commands, ² and ³ for those powers.
fn math(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let braces = pairs(s, b'{', b'}');
    convert(s, 0..s.len(), &braces, true, 0, &mut out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn convert(s: &str, range: std::ops::Range<usize>, braces: &std::collections::HashMap<usize, usize>, in_math: bool, depth: u8, out: &mut String) {
    if depth > MAX_DEPTH {
        out.push_str(&escape_text(&s[range]));
        return;
    }
    let bytes = s.as_bytes();
    // The braced argument at `at`, as a range inside it.
    let arg = |at: usize| -> Option<std::ops::Range<usize>> {
        (bytes.get(at) == Some(&b'{')).then(|| braces.get(&at).copied()).flatten().filter(|&c| c < range.end).map(|c| at + 1..c)
    };
    let mut i = range.start;
    while i < range.end {
        let c = s[i..].chars().next().unwrap_or(' ');
        match c {
            '\\' => {
                let letters = bytes[i + 1..range.end].iter().take_while(|b| b.is_ascii_alphabetic()).count();
                if letters == 0 {
                    let Some(next) = s[i + 1..range.end].chars().next() else {
                        i += 1;
                        continue;
                    };
                    match next {
                        '\\' if !in_math => out.push('\n'),
                        ',' | ';' | ' ' | ':' => out.push(' '),
                        '!' | '/' => {}
                        '(' | '[' => {
                            let close = if next == '(' { "\\)" } else { "\\]" };
                            let from = i + 2;
                            if let Some(end) = s[from..range.end].find(close).map(|e| from + e) {
                                let display = next == '[';
                                if let Some(shown) = equation(&s[from..end], display).filter(|_| !in_math) {
                                    out.push_str(&shown);
                                } else {
                                    let mut inner = String::new();
                                    convert(s, from..end, braces, true, depth + 1, &mut inner);
                                    wrap(out, "*", &inner);
                                }
                                i = end + 2;
                                continue;
                            }
                        }
                        other => out.push_str(&escape_text(&other.to_string())),
                    }
                    i += 1 + next.len_utf8();
                    continue;
                }
                let name = &s[i + 1..i + 1 + letters];
                let mut at = i + 1 + letters;
                if s[at..range.end].starts_with('*') {
                    at += 1;
                }
                while s[at..range.end].starts_with('[') {
                    match s[at..range.end].find(']') {
                        Some(close) => at += close + 1,
                        None => break,
                    }
                }
                let first = arg(at);
                let after_first = first.as_ref().map_or(at, |r| r.end + 1);
                let sub = |r: std::ops::Range<usize>, math: bool, out: &mut String| convert(s, r, braces, math, depth + 1, out);
                let mut end = after_first;
                match name {
                    "textbf" | "mathbf" | "bf" => {
                        let mut inner = String::new();
                        if let Some(r) = first {
                            sub(r, in_math, &mut inner);
                        }
                        wrap(out, "**", &inner);
                    }
                    "emph" | "textit" | "textsl" | "it" => {
                        let mut inner = String::new();
                        if let Some(r) = first {
                            sub(r, in_math, &mut inner);
                        }
                        wrap(out, "*", &inner);
                    }
                    "texttt" | "verb" => {
                        let text = first.map_or(String::new(), |r| unescape(&s[r]));
                        if text.contains('`') || text.trim().is_empty() {
                            out.push_str(&escape_text(&text));
                        } else {
                            out.push('`');
                            out.push_str(&text);
                            out.push('`');
                        }
                    }
                    "href" => {
                        let url = first.map_or(String::new(), |r| unescape(&s[r]));
                        let label_range = arg(after_first);
                        end = label_range.as_ref().map_or(after_first, |r| r.end + 1);
                        let mut label = String::new();
                        if let Some(r) = label_range {
                            sub(r, false, &mut label);
                        }
                        let label = if label.trim().is_empty() { escape_text(&url) } else { label };
                        out.push_str(&format!("[{label}]({})", encode_url(&url)));
                    }
                    "url" => {
                        let url = first.map_or(String::new(), |r| unescape(&s[r]));
                        if is_web_url(&url) {
                            out.push_str(&format!("[{}]({})", escape_text(&url), encode_url(&url)));
                        } else {
                            out.push_str(&escape_text(&url));
                        }
                    }
                    "footnote" => {
                        out.push_str(" (");
                        if let Some(r) = first {
                            sub(r, false, out);
                        }
                        out.push(')');
                    }
                    "cite" | "ref" | "eqref" | "pageref" | "autoref" | "cref" => {
                        let key = first.map_or("", |r| &s[r]);
                        out.push_str(&format!("\\[{}\\]", escape_text(key)));
                    }
                    "frac" | "dfrac" | "tfrac" => {
                        let denominator = arg(after_first);
                        end = denominator.as_ref().map_or(after_first, |r| r.end + 1);
                        let part = |r: Option<std::ops::Range<usize>>| {
                            let mut t = String::new();
                            if let Some(r) = r {
                                convert(s, r, braces, true, depth + 1, &mut t);
                            }
                            let t = t.trim().to_owned();
                            if t.chars().count() > 1 { format!("({t})") } else { t }
                        };
                        out.push_str(&format!("{}/{}", part(first), part(denominator)));
                    }
                    "sqrt" => {
                        out.push_str("√(");
                        if let Some(r) = first {
                            sub(r, true, out);
                        }
                        out.push(')');
                    }
                    "LaTeX" => out.push_str("LaTeX"),
                    "TeX" => out.push_str("TeX"),
                    "today" => out.push_str(&crate::model::today().format("%B %-d, %Y").to_string()),
                    _ if LAYOUT.contains(&name) => {}
                    _ => {
                        if let Some((_, symbol)) = SYMBOLS.iter().chain(MORE_SYMBOLS.iter()).find(|(n, _)| *n == name) {
                            out.push_str(symbol);
                            end = at;
                        } else if let Some(r) = first {
                            // Unknown command: its text, without the command.
                            sub(r, in_math, out);
                        } else {
                            end = at;
                        }
                    }
                }
                i = end;
            }
            '$' if !escaped(s, i) => {
                let mark = if s[i..range.end].starts_with("$$") { "$$" } else { "$" };
                let from = i + mark.len();
                match s[from..range.end].match_indices(mark).map(|(n, _)| from + n).find(|&n| !escaped(s, n)) {
                    Some(close) if !in_math => {
                        if let Some(shown) = equation(&s[from..close], mark == "$$") {
                            out.push_str(&shown);
                            i = close + mark.len();
                            continue;
                        }
                        let mut inner = String::new();
                        convert(s, from..close, braces, true, depth + 1, &mut inner);
                        let inner = inner.split_whitespace().collect::<Vec<_>>().join(" ");
                        wrap(out, "*", &inner);
                        i = close + mark.len();
                    }
                    _ => {
                        if !in_math {
                            out.push_str(&escape_text(mark)); // no closing: a plain dollar sign
                        }
                        i = from;
                    }
                }
            }
            '{' | '}' => i += 1,
            '~' => {
                out.push(' ');
                i += 1;
            }
            '-' if !in_math && s[i..range.end].starts_with("---") => {
                out.push('—');
                i += 3;
            }
            '-' if !in_math && s[i..range.end].starts_with("--") => {
                out.push('–');
                i += 2;
            }
            '`' if s[i..range.end].starts_with("``") => {
                out.push('“');
                i += 2;
            }
            '\'' if s[i..range.end].starts_with("''") => {
                out.push('”');
                i += 2;
            }
            '`' => {
                out.push('‘');
                i += 1;
            }
            '^' if in_math => {
                let power = match arg(i + 1) {
                    Some(r) => {
                        let mut t = String::new();
                        convert(s, r.clone(), braces, true, depth + 1, &mut t);
                        i = r.end + 1;
                        t
                    }
                    None => {
                        let next = s[i + 1..range.end].chars().next().map(String::from).unwrap_or_default();
                        i += 1 + next.len();
                        next
                    }
                };
                match power.trim() {
                    "2" => out.push('²'),
                    "3" => out.push('³'),
                    p if p.chars().count() == 1 => {
                        out.push('^');
                        out.push_str(p);
                    }
                    p => out.push_str(&format!("^({p})")),
                }
            }
            c => {
                out.push_str(&escape_text(&c.to_string()));
                i += c.len_utf8();
            }
        }
    }
}

/// LaTeX's escaped punctuation as written (`\%` → `%`).
fn unescape(s: &str) -> String {
    super::unescape(s)
}

/// An address as a Markdown link destination: spaces and parentheses encoded.
fn encode_url(url: &str) -> String {
    url.replace(' ', "%20").replace('(', "%28").replace(')', "%29")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_reads_like_a_page() {
        let source = "\\documentclass{article}\n\\usepackage{amsmath} % packages\n\\title{Cells \\& \\emph{life}}\n\\author{A. Student}\n\\date{May 2026}\n\\begin{document}\n\\maketitle\n\\section{Intro}\\label{s:intro}\nCells divide\nby \\textbf{mitosis} -- see~\\cite{bio} % note\n\nIt costs 5\\% of $E = mc^2$ and $\\alpha \\leq \\frac{1}{2}$.\\\\\nNew line.\n\\begin{itemize}\n  \\item First *star*\n  \\item[Key] Second\n\\end{itemize}\n\\begin{enumerate}\n\\item One\n\\item Two\n\\end{enumerate}\n\\begin{quote}\nQuoted text\n\\end{quote}\n\\begin{tabular}{ll}\nA & B \\\\ \\hline\n1 & 2 \\\\\n\\end{tabular}\n\\begin{verbatim}\n# raw *text*\n\\end{verbatim}\n\\begin{align}\nx &= 1 \\\\\ny &= 2\n\\end{align}\nSee \\href{https://e.test/a\\%20b}{the site} or \\url{https://ctan.org}.\n\\end{document}\nignored";
        let equations = Reading::new(source).markdown;
        // Notes without equations show readable symbols.
        dollars::enable(false);
        let md = Reading::new(source).markdown;
        dollars::enable(true);
        let expected = "# Cells & *life*\n*A. Student · May 2026*\n\n## Intro\nCells divide by **mitosis** – see \\[bio\\]\n\nIt costs 5% of *E \\= mc²* and *α ≤ 1/2*.\nNew line.\n\n- First \\*star\\*\n- **Key** Second\n\n1. One\n2. Two\n\n> Quoted text\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n~~~~~~\n# raw *text*\n~~~~~~\n\n*x \\= 1*\n*y \\= 2*\n\nSee [the site](https://e.test/a%20b) or [https://ctan.org](https://ctan.org).\n";
        assert_eq!(md, expected);
        let expected = expected
            .replace("*E \\= mc²*", "$E = mc^2$")
            .replace("*α ≤ 1/2*", "$\\alpha \\leq \\frac{1}{2}$")
            .replace("*x \\= 1*\n*y \\= 2*", "$$\\begin{aligned}x &= 1 \\\\ y &= 2  \\end{aligned}$$");
        assert_eq!(equations, expected);
    }

    #[test]
    fn snippets_without_a_preamble_and_unknown_commands_still_read() {
        let md = Reading::new("\\subsection*{Notes}\n1. not a list\n- nor this\n\\foo{kept} \\bar dropped\n\\begin{itemize}\n\\item a\n\\begin{itemize}\n\\item b\n\\end{itemize}\n\\end{itemize}").markdown;
        assert_eq!(md, "### Notes\n1\\. not a list - nor this kept dropped\n\n- a\n  - b\n\n");
        // Deep nesting stays cheap and readable.
        let deep = "\\textbf{".repeat(3000) + "x";
        assert!(Reading::new(&deep).markdown.contains('x'));
        let nested = "\\textbf{".repeat(20_000) + "x" + &"}".repeat(20_000);
        assert!(Reading::new(&nested).markdown.contains('x'));
        let envs = "\\begin{quote}a".repeat(50_000);
        assert!(Reading::new(&envs).markdown.contains('a'));
        assert_eq!(Reading::new("").markdown, "");
    }

    #[test]
    fn environments_may_share_a_line_with_text() {
        let read = |s: &str| Reading::new(s).markdown;
        assert_eq!(read("Before\n\\begin{equation}x=1\\end{equation}\nAfter"), "Before\n\n$$x=1$$\n\nAfter\n");
        assert_eq!(read("\\begin{quote}Quoted\\end{quote}\nAfter"), "> Quoted\n\nAfter\n");
        assert_eq!(read("Text \\begin{quote}in\\end{quote} more"), "Text\n\n> in\n\nmore\n");
        assert_eq!(read("\\begin{verbatim}a*b\\end{verbatim} then"), "~~~~~~\na*b\n~~~~~~\nthen\n");
        assert_eq!(read("\\begin{tabular}{ll} A & B \\\\ 1 & 2 \\end{tabular}"), "| A | B |\n| --- | --- |\n| 1 | 2 |\n\n");
        assert_eq!(read("\\begin{itemize} \\item one \\end{itemize}"), "- one\n\n");
    }

    #[test]
    fn math_that_cant_be_drawn_reads_as_symbols_and_dollars_stay_dollars() {
        let read = |s: &str| Reading::new(s).markdown;
        assert_eq!(read("So \\(x|y\\) and $\\unknown \\alpha$ cost \\$5 or \\$6."), "So $x\\vert y$ and *α* cost \\$5 or \\$6.\n");
        assert_eq!(read("\\begin{align}\nx &= 1 \\label{a} % one\n\\end{align}"), "$$\\begin{aligned}x &= 1 \\label{a}  \\end{aligned}$$\n\n");
        assert_eq!(read("Is $x"), "Is \\$x\n");
        let rows = read(r"\begin{align}a&=b\\|x|&=\|y\|\end{align}");
        assert!(rows.contains(r"b\\\vert x\vert &=\Vert y\Vert"), "{rows}");
    }

    #[test]
    fn source_positions_map_to_their_lines() {
        let source = "\\section{A}\ntext\n\nmore\n";
        let reading = Reading::new(source);
        assert_eq!(reading.markdown, "## A\ntext\n\nmore\n");
        assert_eq!(reading.position(source, 0), 0);
        let more = source.find("more").unwrap();
        assert_eq!(reading.position(source, more), "## A\ntext\n\n".chars().count());
    }
}

//! Where a note's text has equations, and how one is written there.
//!
//! Dollar signs are mostly money, so `$…$` is an equation only when nothing
//! about it reads like an amount: see [`span`].
use std::cell::Cell;

thread_local! {
    /// Settings > Notes > Show equations.
    static ON: Cell<bool> = const { Cell::new(true) };
}

/// Whether notes have equations. When not, a dollar sign is a character like
/// any other.
pub(crate) fn enabled() -> bool {
    ON.get()
}

/// Turn equations on or off; whether that changed it. What was read from
/// Markdown before is out of date then (`EditorState::read_again`).
pub(crate) fn enable(on: bool) -> bool {
    ON.replace(on) != on
}

/// `read` as if there were no equations.
pub(crate) fn without<T>(read: impl FnOnce() -> T) -> T {
    let was = ON.replace(false);
    let out = read();
    ON.set(was);
    out
}

/// An equation in a line of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Dollars {
    /// `$$…$$`, drawn as large as one on a line of its own.
    pub display: bool,
    /// Where its closing dollar signs are.
    pub end: usize,
}

impl Dollars {
    /// How many dollar signs are at each end.
    pub(crate) fn marks(self) -> usize {
        1 + usize::from(self.display)
    }
}

/// The equation that starts with the dollar sign at byte `at` of a line.
///
/// Its source touches both dollar signs, so "$5 and $10" has none. One that
/// touches a letter or digit outside ("US$5 or A$6"), or starts like an amount
/// or a sign and goes on in words ("$20 a month, or 30$"), has to have something only
/// LaTeX does.
pub(crate) fn span(s: &str, at: usize) -> Option<Dollars> {
    if !enabled() {
        return None;
    }
    let bytes = s.as_bytes();
    let display = bytes.get(at + 1) == Some(&b'$');
    let start = at + 1 + usize::from(display);
    let first = s.get(start..)?.chars().next()?;
    if first == '$' || (!display && first.is_whitespace()) {
        return None;
    }
    let mut i = start;
    let end = loop {
        match bytes.get(i)? {
            b'\\' => i += 2,
            b'$' if !display || bytes.get(i + 1) == Some(&b'$') => break i,
            _ => i += 1,
        }
    };
    let tex = s.get(start..end)?;
    if tex.trim().is_empty() || (!display && tex.ends_with(char::is_whitespace)) {
        return None;
    }
    let found = Dollars { display, end };
    let latex = tex.bytes().any(|b| matches!(b, b'\\' | b'^' | b'{'));
    let touches = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    if touches(s[..at].chars().next_back()) || touches(s[end + found.marks()..].chars().next()) {
        let mut letters = tex.chars();
        let variable = letters.next().is_some_and(char::is_alphabetic) && letters.next().is_none();
        return (latex || variable).then_some(found);
    }
    // "Price ($), cost ($)" and "$/day or $/week" go on after a sign.
    let sign = matches!(first, ')' | ']' | ',' | ';' | ':' | '?' | '!' | '/') && tex.len() > 1;
    let digits = tex.trim_start_matches(['-', '+', '.', '~']).starts_with(|c: char| c.is_ascii_digit());
    let amount = display || digits || sign;
    let words = || tex.split(|c: char| !c.is_alphabetic()).any(|w| w.chars().nth(1).is_some());
    let formula = latex || tex.bytes().any(|b| matches!(b, b'_' | b'='));
    (formula || !amount || !words()).then_some(found)
}

/// The source of a line that is a displayed equation and nothing else.
pub(crate) fn alone(line: &str) -> Option<&str> {
    let line = line.trim();
    let tex = line.strip_prefix("$$")?.strip_suffix("$$")?;
    let (mut escaped, mut dollars) = (false, false);
    for b in tex.bytes() {
        // `$$a$$ $$b$$` is two.
        if b == b'$' && !escaped {
            if dollars {
                return None;
            }
            dollars = true;
        } else {
            dollars = false;
        }
        escaped = b == b'\\' && !escaped;
    }
    (enabled() && !escaped && !dollars && !tex.trim().is_empty() && !tex.starts_with('$')).then_some(tex)
}

/// Whether `line` starts or ends an equation of several lines.
pub(crate) fn is_marks(line: &str) -> bool {
    line.ends_with(['$', ' ', '\t', '\r', '\n']) && line.trim() == "$$"
}

/// `tex` without the dollar signs it was copied with.
fn bare(tex: &str) -> &str {
    let tex = tex.trim();
    let inside = |marks: &str| {
        let inner = tex.strip_prefix(marks)?.strip_suffix(marks)?;
        let mut escaped = false;
        let whole = !inner.bytes().any(|b| {
            let dollar = b == b'$' && !escaped;
            escaped = b == b'\\' && !escaped;
            dollar
        });
        (whole && !escaped).then_some(inner)
    };
    inside("$$").or_else(|| inside("$")).unwrap_or(tex)
}

/// `tex` as an equation can have it in a line: on one line, and with nothing
/// that would end it early. Empty when there is nothing to show.
pub(crate) fn tidy(tex: &str) -> String {
    let tex = bare(tex);
    let mut out = String::with_capacity(tex.len());
    let mut chars = tex.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next_if(|c| !c.is_whitespace()) {
                Some(next) => out.extend([c, next]),
                // `\ ` is a space, but nothing at the end.
                None if chars.peek().is_some() => {
                    chars.next();
                    out.push_str("\\ ");
                }
                None => {}
            },
            '$' => out.push_str("\\$"),
            // A comment ends with its line.
            '%' if tex.contains('\n') => while chars.next_if(|c| *c != '\n').is_some() {},
            '\r' | '\n' => out.push(' '),
            _ => out.push(c),
        }
    }
    // `\ ` keeps its space.
    let short = out.trim_end().len();
    if out[..short].bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1 {
        out.truncate(short);
        out.push_str("{}");
        out.insert(short, ' ');
    } else {
        out.truncate(short);
    }
    out
}

/// A tidy equation as it is written between `before` and `after`.
pub(crate) fn write(tex: &str, display: bool, before: Option<char>, after: Option<char>) -> String {
    let marks = if display { "$$" } else { "$" };
    let mut line: String = before.into_iter().collect();
    let at = line.len();
    line.extend([marks, tex, marks]);
    let end = line.len();
    line.extend(after);
    let reads = span(&line, at).is_some_and(|d| d.display == display && d.end + d.marks() == end);
    // Braces change nothing about it and make it LaTeX for sure.
    if reads || !enabled() { line[at..end].to_owned() } else { format!("{marks}{{{tex}}}{marks}") }
}

/// `tex` without the braces [`write`] may have put around it.
pub(crate) fn core(tex: &str) -> &str {
    let Some(inner) = tex.strip_prefix('{').and_then(|t| t.strip_suffix('}')) else { return tex };
    let (mut depth, mut escaped) = (0i32, false);
    for b in inner.bytes() {
        match b {
            b'{' if !escaped => depth += 1,
            b'}' if !escaped => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return tex;
        }
        escaped = b == b'\\' && !escaped;
    }
    if escaped { tex } else { inner }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(s: &str) -> Option<&str> {
        let at = s.find('$')?;
        span(s, at).map(|d| &s[at + d.marks()..d.end])
    }

    #[test]
    fn money_is_not_an_equation() {
        for s in [
            "$5 and $10", "$5", "from $5 to $10", "$5-$10", "$5/$10", "US$5 or A$6", "US$5 or NZ$ 6", "$20 a month, or 30$", "$1,000.00, $2",
            "it costs 5$ or 6$", "$", "$$", "$$$", "$$$$", "a $ b $ c", "$HOME/bin:$PATH", "$foo and $bar", "earn $$ and more $$ now", r"\$x$",
            "$5\u{a0}and $6", "$x", "$x $", "$ x$", "$1$2", r"$x\$",
            "Price ($), cost ($)", "$/day or 2 $/week", "$-5 to me and 6$",
        ] {
            let found = s.char_indices().filter(|(i, c)| *c == '$' && !s[..*i].ends_with(['\\', '$'])).find_map(|(i, _)| span(s, i));
            assert_eq!(found, None, "{s}");
        }
    }

    #[test]
    fn equations_are_found() {
        for (s, tex) in [
            ("$x$", "x"), ("the $n$th term", "n"), ("$x^2$.", "x^2"), ("($a+b$)", "a+b"), ("$5x = 10$", "5x = 10"), ("$2$ and", "2"),
            ("$$x$$", "x"), ("so $$ x + y $$ is", " x + y "), (r"$\$5$", r"\$5"), ("$x$$y$", "x"), (r"$\frac{1}{2}$", r"\frac{1}{2}"),
            ("$5 \\text{ apples}$", "5 \\text{ apples}"), ("$ab$", "ab"), ("$\u{3b1}$", "\u{3b1}"),
        ] {
            assert_eq!(first(s), Some(tex), "{s}");
        }
        enable(false);
        assert_eq!(first("$x$"), None);
        assert_eq!(alone("$$x$$"), None);
        enable(true);
        assert_eq!(alone("  $$ x $$ "), Some(" x "));
        assert_eq!(alone("$$a$$ $$b$$"), None);
        assert_eq!(alone("$$$$"), None);
        assert_eq!(alone(r"$$x\$$"), None);
    }

    #[test]
    fn dollar_signs_inside_stay_and_those_around_go() {
        for (tex, tidied) in [
            (r"\text{Price $5}", r"\text{Price \$5}"), (r"\text{Price \$5}", r"\text{Price \$5}"), ("$x$", "x"), (" $$ x $$ ", "x"),
            ("$a$ + $b$", r"\$a\$ + \$b\$"), (r"$x\$", r"\$x\$"), ("$$", ""),
        ] {
            assert_eq!(tidy(tex), tidied, "{tex}");
        }
    }

    #[test]
    fn what_is_written_reads_back() {
        for tex in ["x", "ab", "5 and more", r"\frac12", "1", "a = b", r"x\ ", "a\nb", r"\\", "x\\", "$", "a$b", "{a}", "{a}{b}", "50\\%", "a % b", "a % b\nc", "é", r"\text{ a}\ "] {
            let tidy = tidy(tex);
            if tidy.is_empty() {
                continue;
            }
            assert_eq!(super::tidy(&tidy), tidy, "{tex:?}");
            for display in [false, true] {
                for before in [None, Some('a'), Some('5'), Some(' '), Some('*')] {
                    for after in [None, Some('b'), Some('6'), Some('$'), Some('.')] {
                        let written = write(&tidy, display, before, after);
                        let mut line: String = before.into_iter().collect();
                        let at = line.len();
                        line += &written;
                        let end = line.len();
                        line.extend(after);
                        let d = span(&line, at).unwrap_or_else(|| panic!("{line:?}"));
                        assert_eq!((d.display, d.end + d.marks()), (display, end), "{line:?}");
                        assert_eq!(core(&line[at + d.marks()..d.end]), core(&tidy), "{line:?}");
                    }
                }
            }
        }
    }
}

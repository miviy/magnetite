//! Markdown typed around text while editing formatted: `**bold**`, `*it*`,
//! `` `code` ``, `~~gone~~`, `==marked==` and `[text](address)` become what
//! they stand for when their last character is typed.
use super::{edit, on_fields, set_link, set_mark, Attr, Caret, Change, Content, Doc, FieldKey, Link, ALL_MARKS, BOLD, CODE, ITALIC, MARK, STRIKE};
use crate::notes::markdown::{commands::link_dest, highlighting};
use std::ops::Range;

/// Markup is looked for this many characters back.
const REACH: usize = 2000;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Makes {
    Marks(u8),
    Link(String),
}

/// Markup typed as plain text, in visible characters: what comes before the
/// text it styles, and after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Typed {
    open: Range<usize>,
    close: Range<usize>,
    makes: Makes,
}

impl Typed {
    /// The markup that ends at `caret`, if that is where some just ended.
    /// A letter after an underscore makes it part of a name, and a web
    /// address may go on after any mark, unless typing goes on `here`,
    /// between them.
    pub(crate) fn ending_at(content: &Content, caret: usize, here: bool) -> Option<Typed> {
        let skip = caret.saturating_sub(REACH);
        // One more, to see what comes after it.
        let part = content.slice(skip..caret + 1);
        let chars: Vec<char> = part.text.chars().collect();
        let caret = caret - skip;
        // Code and links are text of their own, but a web address takes the
        // marks after it.
        let code = |i: usize| part.attr.get(i).is_none_or(|a| a.has(CODE));
        let text = |i: usize| part.attr.get(i).is_some_and(|a| a.link.as_deref().is_none_or(|l| *l == Link::Bare));
        let plain = |i: usize| !code(i) && part.attr[i].link.is_none();
        let ends = |i: usize| !code(i) && text(i);
        let word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
        // In a word, or meant as it is.
        let blocks = |c: Option<&char>| word(c) || c == Some(&'\\');
        let last = caret.checked_sub(1).filter(|&i| ends(i) || chars.get(i) == Some(&')'))?;
        let shift = |r: Range<usize>| r.start + skip..r.end + skip;
        let mark = chars[last];
        let address = |i: usize| part.attr.get(i).is_some_and(|a| a.link.as_deref() == Some(&Link::Bare));
        if !here && (mark == '_' && word(chars.get(caret)) || address(last) && address(caret)) {
            return None;
        }
        // In code or a link still being typed, marks run to `run`.
        let as_written = |start: usize, run: usize| {
            let part: Vec<Option<char>> = (0..start).map(|i| plain(i).then_some(chars[i])).collect();
            unfinished(&part, if mark == '`' { run } else { 0 })
        };
        if mark == ')' {
            // An address may have parentheses of its own.
            let mut inner = 0;
            let from = (0..last).rev().find(|&i| {
                match chars[i] {
                    ')' => inner += 1,
                    '(' if inner == 0 => return true,
                    '(' => inner -= 1,
                    _ => {}
                }
                false
            })?;
            let to: String = chars[from + 1..last].iter().collect();
            let end = from.checked_sub(1).filter(|&i| chars[i] == ']' && plain(i))?;
            // Its text may have code and web addresses, not brackets or links.
            let start = (0..end).rev().find(|&i| matches!(chars[i], '[' | ']') && !code(i))?;
            let before = start.checked_sub(1).and_then(|i| chars.get(i));
            // `![…](…)` is a picture, and `f[i](x)` more likely code.
            let ok = chars[start] == '[' && plain(start) && (start..end).all(text) && !blocks(before) && before != Some(&'!');
            let empty = to.is_empty() || to.contains(char::is_whitespace) || chars[start + 1..end].iter().all(|c| c.is_whitespace());
            return (ok && !empty && !as_written(start, 1)).then(|| Typed {
                open: shift(start..start + 1),
                close: shift(end..caret),
                makes: Makes::Link(link_dest(&to)),
            });
        }
        let run = (0..=last).rev().take_while(|&i| chars[i] == mark && ends(i)).count();
        let marks = match (mark, run) {
            ('*' | '_', 1) => ITALIC,
            ('*' | '_', 2) => BOLD,
            ('*' | '_', 3) => BOLD | ITALIC,
            ('~', 2) => STRIKE,
            ('=', 2) if highlighting() => MARK,
            ('`', 1 | 2) => CODE,
            _ => return None,
        };
        let end = caret - run;
        let before = end.checked_sub(1).map(|i| chars[i])?;
        if before.is_whitespace() || before == '\\' && mark != '`' || chars.get(caret) == Some(&mark) {
            return None;
        }
        // `(*` before a word opens something.
        if word(chars.get(caret)) && !word(Some(&before)) {
            return None;
        }
        // Back to the nearest marks like these that could open.
        let mut at = end;
        while let Some(i) = (0..at).rev().find(|&i| chars[i] == mark && plain(i)) {
            let start = i + 1 - (0..=i).rev().take_while(|&i| chars[i] == mark && plain(i)).count();
            // Code ends at as many backticks as it began with.
            let before = start.checked_sub(1).and_then(|i| chars.get(i));
            // An underscore in a name isn't one.
            let inside = mark == '`' && i + 1 - start != run || mark == '_' && word(before);
            if i + 1 < end && !chars[i + 1].is_whitespace() && !inside {
                // As in `https://a.test/*.js`, unless it is all that's styled.
                let wildcard = mark == '*' && run == 1 && !plain(end) && chars[end - 1] == '/' && (i + 1..end).any(plain);
                return (i + 1 - start == run && !blocks(before) && !wildcard && !as_written(start, run)).then(|| Typed {
                    open: shift(start..i + 1),
                    close: shift(end..caret),
                    makes: Makes::Marks(marks),
                });
            }
            at = start;
        }
        None
    }

    /// Where the text it styled is once the markup is gone.
    pub(crate) fn styled(&self) -> Range<usize> {
        self.open.start..self.close.start - self.open.len()
    }

    /// Where position `at`, no further than the markup, is once that is gone.
    pub(crate) fn moved(&self, at: usize) -> usize {
        let Range { start, end } = self.styled();
        if at <= start { at } else { at.saturating_sub(self.open.len()).clamp(start, end) }
    }

    /// The characters, besides letters and digits, that right after it show
    /// it doesn't end anything: underscores can be part of a name (`_foo_bar`,
    /// `__init__x`), and any marks but code's part of a web address.
    pub(crate) fn goes_on(&self, content: &Content) -> Option<&'static str> {
        let close = content.slice(self.close.clone());
        let marks = matches!(self.makes, Makes::Marks(marks) if marks != CODE);
        if marks && close.attr.iter().any(|a| a.link.is_some()) {
            Some("_/-=&%#")
        } else {
            close.text.starts_with('_').then_some("_")
        }
    }

    /// The note with the markup in field `key` gone and its text styled, or
    /// `None` when Markdown can't write that there.
    pub(crate) fn apply(&self, doc: &Doc, key: FieldKey) -> Option<String> {
        let mut done = false;
        let text = on_fields(doc, &[(key, 0..0)], |doc, key, _| {
            let cut = |doc: &Doc, r: &Range<usize>| Doc::parse(&edit(doc, key, r.clone(), "", &Attr::default()).text);
            let mut new = cut(&cut(doc, &self.close), &self.open);
            let mut want = doc.rich(key).content;
            want.splice(self.close.clone(), "", &Attr::default());
            want.splice(self.open.clone(), "", &Attr::default());
            let within = self.styled();
            match &self.makes {
                Makes::Marks(marks) => {
                    for mark in ALL_MARKS.into_iter().filter(|m| marks & m != 0) {
                        new = Doc::parse(&set_mark(&new, key, within.clone(), mark, true).text);
                    }
                    want.attr[within.clone()].iter_mut().for_each(|a| a.set(*marks, true));
                }
                Makes::Link(to) => {
                    new = Doc::parse(&set_link(&new, key, within.clone(), Some(Link::Url(to.clone())), "").text);
                    let link = Attr::new_link(0, Link::Url(to.clone()));
                    want.attr[within.clone()].iter_mut().for_each(|a| *a = Attr { marks: a.marks & !CODE, ..link.clone() });
                }
            }
            done = new.rich(key).content.same(&want.normalized());
            Change { text: new.src, caret: Caret::Field(key, within.end) }
        });
        done.then_some(text)
    }
}

/// Whether what comes after `before` (`None` for characters of code and
/// links already there) goes into code or a link still being typed, which
/// take it as it is written: `` `__init__ ``, `[[_Inbox_` or `[a](b_c_`.
/// Code begun with `ends` backticks is what just ended.
fn unfinished(before: &[Option<char>], ends: usize) -> bool {
    let at = |i: usize| before.get(i).copied().flatten();
    let (mut code, mut wiki, mut address) = (None, false, 0);
    let mut i = 0;
    while i < before.len() {
        match (at(i), at(i + 1)) {
            (Some('`'), _) => {
                let run = before[i..].iter().take_while(|&&c| c == Some('`')).count();
                let opens = i.checked_sub(1).and_then(at).is_none_or(|c| !c.is_alphanumeric() && c != '\\');
                match code {
                    Some(open) if open == run => code = None,
                    None if opens && !at(i + run).is_some_and(char::is_whitespace) => code = Some(run),
                    _ => {}
                }
                i += run;
                continue;
            }
            (Some('['), Some('[')) => wiki = true,
            (Some(']'), Some(']')) => wiki = false,
            (Some(']'), Some('(')) if address == 0 => {
                address = 1;
                i += 1;
            }
            (Some('('), _) if address > 0 => address += 1,
            (Some(')'), _) if address > 0 => address -= 1,
            (Some(c), _) if c.is_whitespace() => address = 0,
            _ => {}
        }
        i += 1;
    }
    code.is_some_and(|run| run != ends) || wiki || address > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a line shows as after `text` is typed into it, one character at
    /// a time, as Markdown.
    fn typed(text: &str) -> String {
        let key = FieldKey::body(0);
        let mut doc = Doc::parse("");
        let mut at = 0;
        for c in text.chars() {
            doc = Doc::parse(&edit(&doc, key, at..at, &c.to_string(), &Attr::default()).text);
            at += 1;
            let t = Typed::ending_at(&doc.rich(key).content, at, true);
            if let Some((t, new)) = t.and_then(|t| t.apply(&doc, key).map(|new| (t, new))) {
                doc = Doc::parse(&new);
                at = t.styled().end;
            }
        }
        doc.src
    }

    #[test]
    fn typed_markup_becomes_what_it_stands_for() {
        for same in [
            "a **bold** b",
            "**one two**, three",
            "*it* and `co_de*` (~~gone~~) ==mark==",
            "***both***",
            "say \"*so*\"",
            "[site](https://e.test/a_b) on",
            "*a **b** c*",
            "`__init__` and `a*b*`, **so**",
            "it`s **so**",
            "[init](__init__.py) (*so*)",
            "`[a](b)` and ``a `b` c``",
        ] {
            assert_eq!(typed(same), same);
        }
        assert_eq!(typed("__bold__ _it_"), "**bold** *it*");
        assert_eq!(typed("_it_, __so__."), "*it*, **so**.");
        assert_eq!(typed("[Mercury](https://e.test/a_(b)) *on*"), "[Mercury](https://e.test/a_%28b%29) *on*");
        // A link's text has one style.
        assert_eq!(typed("[a *b*](x)"), "[a b](x)");
        assert_eq!(typed("[`a[0]` is](x)"), "[a\\[0\\] is](x)");
        assert_eq!(typed("[https://a.test](https://b.test) *on*"), "[https://a.test](https://b.test) *on*");
        for same in ["**https://a.test** b", "(*https://a.test*, b)", "`https://a.test`", "~~https://a.test/b~~ ==so==", "**see https://a.test/x_y** b"] {
            assert_eq!(typed(same), same);
        }
        assert_eq!(typed("_https://a.test_"), "*https://a.test*");
        assert_eq!(typed("https://a.test/_x_/*b* c"), "https://a.test/_x_/*b* c");
        assert_eq!(typed("*see* **the https://a.test/** b"), "*see* **the https://a.test/** b");
        assert_eq!(typed("`curl https://a.test/` b"), "`curl https://a.test/` b");
        assert_eq!(typed("[see https://a.test/x now](https://b.test)"), "[see https://a.test/x now](https://b.test)");
    }

    #[test]
    fn other_text_stays_as_typed() {
        for plain in [
            "2 * 3 * 4",
            "2*3*4",
            "snake_case_name_",
            "a == b == c",
            "x==1==",
            "f(*args, **more)",
            "**",
            "****",
            "* a*",
            "~once~",
            "\\*so*",
            "a[i](x)",
            "![alt](x)",
            "[ ](x)",
            "[a](b c)",
            "(a) b) c)",
            "[[_Inbox_",
            "``a *b*",
            "*5\\*",
            "*a https://a.test/*.js",
        ] {
            let doc = Doc::parse(&typed(plain));
            let c = doc.rich(FieldKey::body(0)).content;
            assert_eq!(c.text, plain);
            assert!(c.attr.iter().all(|a| a.marks == 0) && (!c.styled() || plain.contains("http")), "{plain}: {}", doc.src);
        }
    }

    #[test]
    fn markup_typed_in_a_cell_stays_in_it() {
        let doc = Doc::parse("| \\*\\*a\\|b\\*\\* | c |\n| --- | --- |");
        let key = FieldKey::body(0);
        let c = doc.rich(key).content;
        assert_eq!(c.text, "**a|b**");
        let t = Typed::ending_at(&c, 7, false).expect("bold");
        assert_eq!(t.apply(&doc, key).as_deref(), Some("| **a\\|b** | c |\n| --- | --- |"));
    }
}

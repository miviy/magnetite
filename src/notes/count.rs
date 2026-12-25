//! The counter under a note: words, characters and the rest.
//!
//! Counted is the text a reader sees. Markdown is read as formatted editing
//! reads it ([`Doc`]) and LaTeX with the spell checker's reader, so `**bold**` is one
//! word of four letters and a link's address is nothing, unless Settings
//! asks to count the markup too.
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use super::{
    format::Format,
    latex::{self, As},
    markdown::{
        self,
        rich::{Doc, FieldKey, Kind},
    },
};
use crate::{customize::LayoutItem, icons::Icon};

/// Something the counter can show (Settings > Notes > Word count).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Count {
    Words,
    Characters,
    /// Characters without the spaces between them.
    NoSpaces,
    Paragraphs,
    Lines,
    ReadingTime,
}

impl LayoutItem for Count {
    const ALL: &'static [Self] =
        &[Count::Words, Count::Characters, Count::NoSpaces, Count::Paragraphs, Count::Lines, Count::ReadingTime];

    fn id(self) -> &'static str {
        match self {
            Count::Words => "words",
            Count::Characters => "characters",
            Count::NoSpaces => "characters_no_spaces",
            Count::Paragraphs => "paragraphs",
            Count::Lines => "lines",
            Count::ReadingTime => "reading_time",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Count::Words => "Words",
            Count::Characters => "Characters",
            Count::NoSpaces => "Characters without spaces",
            Count::Paragraphs => "Paragraphs",
            Count::Lines => "Lines",
            Count::ReadingTime => "Reading time",
        }
    }

    fn shown_by_default(self) -> bool {
        matches!(self, Count::Words | Count::Characters)
    }
}

impl Count {
    pub fn icon(self) -> Icon {
        match self {
            Count::Words => Icon::Text,
            Count::Characters | Count::NoSpaces => Icon::Font,
            Count::Paragraphs => Icon::Page,
            Count::Lines => Icon::Numbers,
            Count::ReadingTime => Icon::Clock,
        }
    }

    /// Its value, out of `whole` when only part is counted: "12 of 1,234".
    pub(crate) fn value(self, part: Option<&Counts>, whole: &Counts, wpm: u32) -> String {
        let value = |c: &Counts| match self {
            Count::ReadingTime => duration(c.minutes(wpm)),
            _ => grouped(self.number(c)),
        };
        match part {
            Some(part) => format!("{} of {}", value(part), value(whole)),
            None => value(whole),
        }
    }

    /// Its value with its unit: "12 of 1,234 words".
    pub(crate) fn phrase(self, part: Option<&Counts>, whole: &Counts, wpm: u32) -> String {
        let unit = match (self, self.number(whole)) {
            (Count::Words, 1) => "word",
            (Count::Words, _) => "words",
            (Count::Characters, 1) => "character",
            (Count::Characters, _) => "characters",
            (Count::NoSpaces, 1) => "character without spaces",
            (Count::NoSpaces, _) => "characters without spaces",
            (Count::Paragraphs, 1) => "paragraph",
            (Count::Paragraphs, _) => "paragraphs",
            (Count::Lines, 1) => "line",
            (Count::Lines, _) => "lines",
            (Count::ReadingTime, _) => "read",
        };
        format!("{} {unit}", self.value(part, whole, wpm))
    }

    fn number(self, c: &Counts) -> usize {
        match self {
            Count::Words | Count::ReadingTime => c.words,
            Count::Characters => c.characters,
            Count::NoSpaces => c.characters.saturating_sub(c.spaces),
            Count::Paragraphs => c.paragraphs,
            Count::Lines => c.lines,
        }
    }
}

/// `n` with its thousands apart: 1,234,567.
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

fn duration(minutes: usize) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{} h", grouped(h)),
        (h, m) => format!("{} h {m} min", grouped(h)),
    }
}

/// What a text, or part of one, holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub words: usize,
    /// As a reader counts them (an accented letter or an emoji is one),
    /// spaces included and line breaks not.
    pub characters: usize,
    pub spaces: usize,
    /// Lines with text, each a paragraph as in a word processor; a table or
    /// a block of code is one. In LaTeX a blank line ends a paragraph.
    pub paragraphs: usize,
    /// Lines as written, blank ones too; one that wraps is one.
    pub lines: usize,
}

impl Counts {
    /// Minutes to read the words at `wpm` words a minute, to the nearest
    /// one; any text takes at least one.
    fn minutes(&self, wpm: u32) -> usize {
        let wpm = wpm.max(1) as usize;
        ((self.words + wpm / 2) / wpm).max(usize::from(self.words > 0))
    }
}

/// Counts what bytes `within` of `text` hold. `markup` counts formatting
/// symbols as text. `doc`: `text` as formatted editing has read it already.
pub(crate) fn count(text: &str, doc: Option<&Doc>, format: Format, markup: bool, within: Range<usize>) -> Counts {
    let Some(part) = text.get(within.clone()) else { return Counts::default() };
    let mut counts = match format {
        Format::Markdown => match doc {
            Some(doc) => read_markdown(doc, &within),
            None => read_markdown(&Doc::parse(text), &within),
        },
        Format::Latex => read_latex(text, &within),
        _ => read_plain(part),
    };
    if markup && matches!(format, Format::Markdown | Format::Latex) {
        // The paragraphs are the same ones.
        counts = Counts { paragraphs: counts.paragraphs, ..read_plain(part) };
    }
    let breaks = part.bytes().filter(|b| *b == b'\n').count();
    counts.lines = breaks + usize::from(!part.is_empty() && !part.ends_with('\n'));
    counts
}

fn read_plain(text: &str) -> Counts {
    let mut tally = Tally::default();
    for line in text.lines() {
        tally.text(line);
        tally.end_paragraph();
    }
    tally.counts
}

fn read_markdown(doc: &Doc, within: &Range<usize>) -> Counts {
    let mut tally = Tally::default();
    let first = doc.blocks.partition_point(|b| b.range.end < within.start);
    for (at, block) in doc.blocks.iter().enumerate().skip(first) {
        if block.range.start >= within.end {
            break;
        }
        // The part of a field that is counted, and where that is in it.
        let part = |field: &Range<usize>| {
            let inside = within.start.clamp(field.start, field.end) - field.start..within.end.clamp(field.start, field.end) - field.start;
            (&doc.src[field.clone()], inside)
        };
        match &block.kind {
            Kind::Text(line) => {
                let (s, inside) = part(&line.content);
                markdown::visible_parts(s, inside, |s| tally.text(s));
            }
            Kind::Code(code) => {
                let (s, inside) = part(&code.body);
                tally.lines(s.get(inside).unwrap_or_default());
            }
            // Code in a quote, shown as its source.
            Kind::Raw => {
                let (s, inside) = part(&block.range);
                tally.lines(s.get(inside).unwrap_or_default());
            }
            Kind::Table(table) => {
                for (row, cells) in table.rows.iter().enumerate() {
                    // A cell past the last column doesn't show.
                    for col in 0..cells.cells.len().min(table.cols) {
                        let key = FieldKey { block: at, row, col };
                        let inside = doc.field_offset(key, within.start)..doc.field_offset(key, within.end);
                        markdown::visible_parts(&doc.field_source(key), inside, |s| tally.text(s));
                        tally.end_word();
                    }
                }
            }
            Kind::Rule | Kind::Image | Kind::Equation(_) => {}
        }
        tally.end_paragraph();
    }
    tally.counts
}

fn read_latex(text: &str, within: &Range<usize>) -> Counts {
    let mut tally = Tally::default();
    let mut shown = Vec::new();
    latex::shown(text, within.clone(), |part, how| shown.push((part, how)));
    let mut shown = shown.into_iter().peekable();
    let mut end = text[..within.start].rfind('\n').map_or(0, |n| n + 1);
    for line in text[end..].split_inclusive('\n') {
        let start = end;
        end += line.len();
        if start >= within.end {
            break;
        }
        // A line of a verbatim environment, blank or not, is only code.
        let code = shown.peek().is_some_and(|(part, how)| *how == As::Code && *part == (start..end));
        if !code && latex::starts_block(line) {
            tally.end_paragraph();
        }
        let mut last = start;
        while let Some((part, how)) = shown.next_if(|(part, _)| part.start < end) {
            // A word goes on past a command (`un\emph{like}ly`) unless what
            // was left out shows as space or stands apart.
            let skipped = text.get(last..part.start).unwrap_or_default();
            let parts = skipped.contains(|c: char| c.is_whitespace() || c == '&') || ["\\\\", "\\footnote"].iter().any(|s| skipped.contains(s));
            if parts {
                tally.end_word();
            }
            last = part.end;
            let piece = text.get(part.start.max(within.start)..part.end.min(within.end)).unwrap_or_default();
            let piece = piece.trim_end_matches(['\r', '\n']);
            tally.text(match piece {
                "~" if how == As::Text => " ",
                // TeX ignores space at the start of a line or a paragraph.
                _ if how == As::Text && (part.start == start || !tally.in_paragraph) => piece.trim_start(),
                _ => piece,
            });
        }
        tally.end_word();
        if !code && latex::is_heading(line) {
            tally.end_paragraph();
        }
    }
    tally.counts
}

/// Adds text up as it comes, a piece at a time.
#[derive(Default)]
struct Tally {
    counts: Counts,
    /// The word being read is counted already.
    in_word: bool,
    /// So is the paragraph.
    in_paragraph: bool,
}

impl Tally {
    /// Text that continues what came before it.
    fn text(&mut self, s: &str) {
        let spaces = self.counts.spaces;
        let characters = self.counts.characters;
        if s.is_ascii() {
            self.ascii(s.as_bytes());
        } else {
            self.unicode(s);
        }
        let blank = self.counts.characters - characters <= self.counts.spaces - spaces;
        if !blank && !self.in_paragraph {
            self.in_paragraph = true;
            self.counts.paragraphs += 1;
        }
    }

    /// Lines of one paragraph.
    fn lines(&mut self, s: &str) {
        for line in s.lines() {
            self.text(line);
            self.end_word();
        }
    }

    fn end_word(&mut self) {
        self.in_word = false;
    }

    fn end_paragraph(&mut self) {
        self.in_word = false;
        self.in_paragraph = false;
    }

    /// A word is a run between spaces that has a letter or digit in it, so
    /// a lone dash or bullet is none.
    fn ascii(&mut self, s: &[u8]) {
        let mut in_word = self.in_word;
        let (mut words, mut spaces) = (0, 0);
        for b in s {
            let space = matches!(b, b' ' | b'\t'..=b'\r');
            let starts = b.is_ascii_alphanumeric() & !in_word;
            spaces += usize::from(space);
            words += usize::from(starts);
            in_word = (in_word | starts) & !space;
        }
        self.in_word = in_word;
        self.counts.words += words;
        self.counts.spaces += spaces;
        self.counts.characters += s.len();
    }

    /// Chinese and Japanese are written without spaces: each character is a
    /// word there, as word processors count them.
    fn unicode(&mut self, s: &str) {
        let mut chars = 0;
        let mut alone = true;
        for c in s.chars() {
            chars += 1;
            alone &= stands_alone(c);
            if c.is_whitespace() {
                self.counts.spaces += 1;
                self.in_word = false;
            } else if is_word_by_itself(c) {
                self.counts.words += 1;
                self.in_word = false;
            } else if parts_words(c) {
                self.in_word = false;
            } else if !self.in_word && c.is_alphanumeric() {
                self.counts.words += 1;
                self.in_word = true;
            }
        }
        // Finding accents and joined emoji takes far longer than the rest.
        self.counts.characters += if alone { chars } else { s.graphemes(true).count() };
    }
}

/// Chinese characters and Japanese kana.
fn is_word_by_itself(c: char) -> bool {
    matches!(c, '\u{3005}'..='\u{3007}' | '\u{3041}'..='\u{3096}' | '\u{309d}'..='\u{309f}' | '\u{30a1}'..='\u{30fa}'
        | '\u{30fc}'..='\u{312f}' | '\u{31a0}'..='\u{31bf}' | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff66}'..='\u{ff9d}' | '\u{20000}'..='\u{3ffff}')
}

/// Punctuation that parts words without a space beside it: long dashes, the
/// zero-width space, and full-width punctuation.
fn parts_words(c: char) -> bool {
    matches!(c, '\u{200b}' | '\u{2014}' | '\u{2015}' | '\u{3001}'..='\u{303f}' | '\u{30fb}'
        | '\u{ff01}'..='\u{ff0f}' | '\u{ff1a}'..='\u{ff20}' | '\u{ff3b}'..='\u{ff40}' | '\u{ff5b}'..='\u{ff65}')
}

/// Never part of a longer character when only such ones surround it:
/// common letters and signs, without combining marks, joiners and
/// variation selectors.
fn stands_alone(c: char) -> bool {
    matches!(c, '\0'..='\u{2ff}' | '\u{370}'..='\u{482}' | '\u{48a}'..='\u{556}' | '\u{1e00}'..='\u{1fff}'
        | '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205e}' | '\u{2070}'..='\u{20bf}' | '\u{2100}'..='\u{2bff}'
        | '\u{3000}'..='\u{3029}' | '\u{3030}'..='\u{3098}' | '\u{309b}'..='\u{a48c}' | '\u{ac00}'..='\u{d7a3}'
        | '\u{f900}'..='\u{faff}' | '\u{ff01}'..='\u{ff9d}' | '\u{20000}'..='\u{3ffff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str, format: Format) -> Counts {
        count(text, None, format, false, 0..text.len())
    }

    fn markdown(text: &str) -> [usize; 4] {
        let c = all(text, Format::Markdown);
        [c.words, c.characters, c.paragraphs, c.lines]
    }

    fn plain(text: &str) -> [usize; 4] {
        let c = all(text, Format::Text);
        [c.words, c.characters, c.paragraphs, c.lines]
    }

    #[test]
    fn plain_text_counts_what_is_written() {
        assert_eq!(plain(""), [0, 0, 0, 0]);
        assert_eq!(plain("one two  three"), [3, 14, 1, 1]);
        // Line breaks of either kind aren't characters, and a last one adds no line.
        assert_eq!(plain("a b\r\n\r\nc\r\n"), [3, 4, 2, 3]);
        assert_eq!(plain("a b\n\nc\n"), [3, 4, 2, 3]);
        assert_eq!(plain("\n\n"), [0, 0, 0, 2]);
        assert_eq!(plain("   \t "), [0, 5, 0, 1]);
        // Symbols stay: the text is literal.
        assert_eq!(plain("# not *bold*"), [2, 12, 1, 1]);
        let c = all("one two  three", Format::Text);
        assert_eq!((c.spaces, Count::NoSpaces.number(&c)), (3, 11));
    }

    #[test]
    fn words_need_a_letter_or_digit() {
        assert_eq!(plain("a - b \u{2013} c & ... 3.5% don\u{2019}t well-known")[0], 6);
        assert_eq!(plain("so\u{2014}then")[0], 2, "a long dash parts words");
        assert_eq!(plain("caf\u{e9} \u{41f}\u{440}\u{438}\u{432}\u{435}\u{442} \u{1f600}")[0], 2);
        assert_eq!(plain("\u{4f60}\u{597d}\u{ff0c}\u{4e16}\u{754c}\u{3002}")[0], 4, "Chinese has no spaces");
        assert_eq!(plain("Rust\u{8a00}\u{8a9e}v2")[0], 4);
        assert_eq!(plain("\u{d55c}\u{ad6d}\u{c5b4} \u{acf5}\u{bd80}")[0], 2, "Korean does");
    }

    #[test]
    fn characters_are_what_a_reader_sees() {
        // Composed and decomposed accents, a family, a flag and a thumb.
        assert_eq!(plain("\u{e9}e\u{301}")[1], 2);
        assert_eq!(plain("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}")[1], 1);
        assert_eq!(plain("\u{1f1eb}\u{1f1f7}\u{1f44d}\u{1f3fd}!")[1], 3);
        // The short cut for text without such characters agrees.
        for c in (0..=0x3ffff).filter_map(char::from_u32).filter(|c| stands_alone(*c) && !matches!(c, '\r' | '\n')) {
            for pair in [[c, 'a'], ['a', c], [c, c], ['\u{ac00}', c], ['\u{4e00}', c]] {
                assert_eq!(String::from_iter(pair).graphemes(true).count(), 2, "{pair:?}");
            }
        }
    }

    #[test]
    fn markdown_counts_only_what_shows() {
        assert_eq!(markdown("# A **bold** title #\n"), [3, 12, 1, 1]);
        assert_eq!(markdown("un**believ**able"), [1, 12, 1, 1]);
        assert_eq!(markdown("- [x] done\n- [ ] not yet\n1. first\n> said"), [5, 20, 4, 4]);
        assert_eq!(markdown("see [the page](https://example.com/a) and [[Week 1|notes]]"), [5, 22, 1, 1]);
        assert_eq!(markdown("[[Week 1]] `x = 1` \\*"), [4, 14, 1, 1]);
        assert_eq!(markdown("[a\\_b](x)")[1], 3, "a label's escape doesn't show");
        assert_eq!(markdown("---\n\n![alt words](p.png)\n"), [0, 0, 0, 3]);
        assert_eq!(markdown("look ![alt words](p.png) here"), [2, 10, 1, 1]);
        assert_eq!(markdown("```rust\nlet x = 1;\n\nx\n```\nafter"), [5, 16, 2, 6]);
        assert_eq!(markdown("| a b | c |\n| --- | --- |\n| d | \\| |\n\nend"), [5, 9, 2, 5]);
        assert_eq!(markdown("> ```\n> code\n> ```\n")[0], 1);
        assert_eq!(markdown("| a | b |\n|---|---|\n| c | d | hidden words |"), [4, 4, 1, 3]);
        assert_eq!(markdown("| `a\\|b` |\n|---|\n| c |"), [2, 4, 1, 3]);
    }

    #[test]
    fn markup_counts_as_text_when_asked() {
        let text = "# A **bold** title\n\n| a | b |\n|---|---|\n";
        let c = count(text, None, Format::Markdown, true, 0..text.len());
        assert_eq!((c.words, c.characters, c.paragraphs, c.lines), (5, 36, 2, 4));
    }

    #[test]
    fn latex_counts_its_prose() {
        let text = "\\documentclass{article}\n\\begin{document}\n\\section{The Start}\nA \\emph{fine} day,\n  so$x$ far. % no\n\nNext~one\\\\two\n\\begin{itemize}\n\\item uno\n\\item due\n\\end{itemize}\n\\end{document}\n";
        let c = all(text, Format::Latex);
        assert_eq!((c.words, c.paragraphs, c.lines), (12, 5, 12));
        let from = text.find("A \\emph").unwrap();
        let to = text.find(" day").unwrap();
        let c = count(text, None, Format::Latex, false, from..to);
        assert_eq!((c.words, c.characters, c.paragraphs), (2, 6, 1));
        assert_eq!(all("\\section{A}\n\\item one\n", Format::Latex).characters, 4);
        let latex = |text: &str| {
            let c = all(text, Format::Latex);
            [c.words, c.characters, c.paragraphs]
        };
        // Code and escaped symbols show; sizes and layout don't.
        assert_eq!(latex("Run \\texttt{git status} now"), [4, 18, 1]);
        assert_eq!(latex("Try\n\\begin{verbatim}\n  ls ~\n\\end{verbatim}\n"), [2, 9, 2]);
        // A block of code is one paragraph, whatever is in it.
        let code = "Try\n\\begin{verbatim}\nx\n\n\\item y\n\\section{z}\n  \\end{verbatim}\nand";
        assert_eq!(latex(code)[2], 3);
        assert_eq!(latex("R\\&D is 50\\% \\verb|a~b|"), [4, 14, 1]);
        assert_eq!(latex("\\pagestyle{empty}\none\\\\[2pt]two"), [2, 6, 1]);
        assert_eq!(latex("\\url{https://a.b/~c?d&e}"), [1, 18, 1]);
        assert_eq!(latex("a & b~c\\footnote{d}"), [4, 7, 1]);
    }

    #[test]
    fn a_selection_counts_only_what_is_in_it() {
        let text = "# One two\n\nThree **four five** [six](https://example.com) \u{4e03}\n\n| a | b |\n|---|---|\n| c | d |\n\n```\nx y\nz\n```\n";
        let part = |from: &str, to: &str| {
            let r = text.find(from).unwrap()..text.find(to).unwrap() + to.len();
            count(text, None, Format::Markdown, false, r)
        };
        let c = part("two", "Three");
        assert_eq!((c.words, c.characters, c.paragraphs, c.lines), (2, 8, 2, 3));
        assert_eq!(part("ur five", "ve*").words, 2, "part of a word is one");
        assert_eq!(part("https", "example").words, 0, "in a link's address");
        assert_eq!(part("| b", "| c").words, 2);
        assert_eq!(part("y\nz", "z").words, 2);
        // Every whole selection adds up to the note.
        assert_eq!(count(text, None, Format::Markdown, false, 0..text.len()), all(text, Format::Markdown));
        // A place inside a character or past the end counts nothing.
        let seven = text.find('\u{4e03}').unwrap();
        assert_eq!(count(text, None, Format::Markdown, false, seven..seven + 1), Counts::default());
        assert_eq!(count(text, None, Format::Markdown, false, 0..text.len() + 9), Counts::default());
        // No range, however odd, breaks it.
        let latex = "\\section{\u{e9} b}\nR\\&D~x\\\\[2pt]y \\texttt{c d} \\verb|e f|\n\\begin{verbatim}\n g~h\n\\end{verbatim} $x$ i";
        for (text, format) in [(text, Format::Markdown), (text, Format::Text), (text, Format::Latex), (latex, Format::Latex)] {
            for from in 0..text.len() {
                for to in from..text.len() {
                    let whole = all(text, format);
                    let c = count(text, None, format, false, from..to);
                    assert!(c.words <= whole.words && c.characters <= whole.characters && c.spaces <= c.characters, "{format:?} {from}..{to}");
                }
            }
        }
    }

    /// Formatted editing and the counter read a note alike.
    #[test]
    fn markdown_agrees_with_formatted_editing() {
        use crate::notes::markdown::rich::Link;
        let text = "# T *i* tle ##\n* a `b*c` ~~d~~ ==e== <https://example.com/x>\n> q __u__ \\[ \\\\ [**l** \\] m](n) o\n\nhttps://example.com. ***x*** y_z_w [[A|B]][[C]]\n![pic](a.png) after\n12) n\n   indented\n";
        let doc = Doc::parse(text);
        let mut shown = 0;
        for block in 0..doc.blocks.len() {
            let content = doc.rich(FieldKey::body(block)).content;
            let image = |a: &markdown::rich::Attr| matches!(a.link.as_deref(), Some(Link::Image(_)));
            shown += content.attr.iter().filter(|a| !image(a)).count();
        }
        assert_eq!(all(text, Format::Markdown).characters, shown);
        assert_eq!(count(text, Some(&doc), Format::Markdown, false, 0..text.len()), all(text, Format::Markdown));
    }

    #[test]
    fn values_read_well() {
        let whole = Counts { words: 1234, characters: 1_234_567, spaces: 1000, paragraphs: 1, lines: 12 };
        let part = Counts { words: 1, characters: 5, ..Counts::default() };
        assert_eq!(Count::Words.phrase(None, &whole, 240), "1,234 words");
        assert_eq!(Count::Words.phrase(Some(&part), &whole, 240), "1 of 1,234 words");
        assert_eq!(Count::Words.phrase(None, &part, 240), "1 word");
        assert_eq!(Count::Characters.phrase(None, &whole, 240), "1,234,567 characters");
        assert_eq!(Count::NoSpaces.value(None, &whole, 240), "1,233,567");
        assert_eq!(Count::Paragraphs.phrase(None, &whole, 240), "1 paragraph");
        assert_eq!(Count::ReadingTime.phrase(None, &whole, 240), "5 min read");
        assert_eq!(Count::ReadingTime.phrase(Some(&part), &whole, 240), "1 min of 5 min read");
        assert_eq!(Count::ReadingTime.phrase(None, &whole, 0), "20 h 34 min read", "a speed of nothing is one");
        assert_eq!(Count::ReadingTime.value(None, &Counts::default(), 240), "0 min");
        assert_eq!([0, 999, 1000, 100_000].map(grouped), ["0", "999", "1,000", "100,000"]);
    }

    /// `cargo test --release counting_speed -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn counting_speed() {
        let markdown = "## A heading here\n\nSome **bold** text with a [link](https://example.com) and `code` in it, then more words that are plain.\n- an item\n- [ ] another item\n\nA plain paragraph, longer than the rest, as most of what people write is only text without any marks at all in it.\n\n";
        let accents = "Le caf\u{e9} \u{e9}tait d\u{e9}j\u{e0} ferm\u{e9} quand nous sommes arriv\u{e9}s \u{e0} la gare, \u{ab} trop tard \u{bb}.\n";
        let chinese = "\u{4eca}\u{5929}\u{5929}\u{6c14}\u{5f88}\u{597d}\u{ff0c}\u{6211}\u{4eec}\u{53bb}\u{516c}\u{56ed}\u{6563}\u{6b65}\u{3002}\n";
        let latex = "\\section{A title}\nSome \\emph{fine} text with $x^2$ in it, and more after that which is plain.\n\n";
        for (name, sample, format) in [
            ("markdown", markdown, Format::Markdown),
            ("accents", accents, Format::Markdown),
            ("chinese", chinese, Format::Markdown),
            ("plain text", markdown, Format::Text),
            ("latex", latex, Format::Latex),
        ] {
            let text = sample.repeat((1 << 20) / sample.len());
            let start = std::time::Instant::now();
            for _ in 0..20 {
                std::hint::black_box(count(&text, None, format, false, 0..text.len()));
            }
            println!("{name}: {:?} for 1 MB", start.elapsed() / 20);
            let doc = Doc::parse(&text);
            let start = std::time::Instant::now();
            for _ in 0..20 {
                std::hint::black_box(count(&text, Some(&doc), format, false, 0..text.len()));
            }
            println!("{name}, read already: {:?}", start.elapsed() / 20);
        }
    }
}

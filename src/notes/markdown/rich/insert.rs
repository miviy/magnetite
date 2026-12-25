//! Pasting lines at the caret in formatted editing: text formatted in
//! another app (already turned into Markdown), and plain text that stays
//! exactly as it reads.
use super::*;

/// Insert `pasted`, Markdown made from another app's formatting, over
/// visible characters `range`. A single line joins the line it is pasted
/// into; headings, lists, tables and code among several get lines of their
/// own.
pub(crate) fn formatted(doc: &Doc, key: FieldKey, range: Range<usize>, pasted: &str) -> Change {
    let new = Doc::parse(pasted);
    let Some(Kind::Text(at)) = doc.blocks.get(key.block).map(|b| &b.kind) else {
        return inline(doc, key, range, &pasted.replace('\n', " "));
    };
    let first = style(&new.blocks[0]);
    let joins = first == Some(LineStyle::default());
    // Pasted into an empty item of a list, a list takes the item's place.
    let listed = |s: LineStyle| s.list.is_some_and(|l| l != List::Quote);
    let into_list = listed(at.style) && first.is_some_and(listed);
    if let ([Blk { kind: Kind::Text(parts), .. }], n) = (&new.blocks[..], doc.rich(key).len()) {
        let own_line = n <= range.len() && (into_list || at.style == LineStyle::default());
        if joins || !own_line {
            return inline(doc, key, range, &pasted[parts.content.clone()]);
        }
    }
    // Its first item goes where the one it replaces is, the others with it.
    let own = first.filter(|_| into_list).map_or(0, |s| s.indent);
    let numbers = at.style.list == Some(List::Number) && first.is_some_and(|s| s.list == Some(List::Number));
    let nl = doc.newline;
    let mut lines = Lines::new(doc, key, range);
    let mut begun = true;
    let mut rest = &new.blocks[..];
    if joins {
        let src = &pasted[rest[0].range.clone()];
        lines.first(&pasted_text(src), &[src]);
        rest = &rest[1..];
    } else if lines.left.is_empty() {
        begun = false;
        if first.is_none() && row_before(&doc.src, lines.line.start) {
            lines.out.push_str(nl);
        }
    } else {
        lines.first(&Content::default(), &[""]);
    }
    for (i, b) in rest.iter().enumerate() {
        if begun {
            lines.out.push_str(nl);
        }
        let start = b.range.start + pasted[b.range.clone()].bytes().take(own).take_while(|b| *b == b' ').count();
        let mut src = Cow::Borrowed(&pasted[start..b.range.end]);
        let mut parts = match &b.kind {
            Kind::Text(p) => {
                let style = LineStyle { indent: p.style.indent.saturating_sub(start - b.range.start), ..p.style };
                Some(LineParts { style, content: p.content.start.saturating_sub(start)..p.content.end - start })
            }
            _ => None,
        };
        if let Some(p) = parts.as_mut().filter(|_| numbers && !begun) {
            // The first item takes the number of the one it replaces.
            let digits = src.bytes().take_while(u8::is_ascii_digit).count();
            let number = lines.number.to_string();
            p.content = p.content.start + number.len() - digits..p.content.end + number.len() - digits;
            src.to_mut().replace_range(..digits, &number);
        }
        begun = true;
        if into_list && parts.is_some() && !src.is_empty() {
            // A list keeps its nesting inside the one it is pasted into.
            lines.out.push_str(&lines.prefix[..at.style.indent]);
        }
        match parts {
            _ if i + 1 < rest.len() => lines.out.push_str(&lines::with_newlines(&src, nl)),
            Some(p) => lines.last(p.style, &src[..p.content.start], &pasted_text(&src[p.content.clone()]), &[&src[p.content]]),
            None => {
                lines.out.push_str(&lines::with_newlines(&src, nl));
                lines.after_block();
                if lines.right.is_empty() && matches!(b.kind, Kind::Table(_)) && row_after(&doc.src, lines.line.end) {
                    lines.out.push_str(nl);
                }
            }
        }
    }
    lines.finish(numbers)
}

/// Whether the line before the one at `start` is a table's, which a table
/// right under it would join.
fn row_before(src: &str, start: usize) -> bool {
    src[..start].strip_suffix('\n').is_some_and(|t| t.rsplit('\n').next().unwrap_or(t).trim_start().starts_with('|'))
}

/// The same for the line after the one that ends at `end`.
fn row_after(src: &str, end: usize) -> bool {
    src[end..].trim_start_matches('\r').strip_prefix('\n').is_some_and(|t| t.trim_start_matches([' ', '\t']).starts_with('|'))
}

fn style(b: &Blk) -> Option<LineStyle> {
    match &b.kind {
        Kind::Text(parts) => Some(parts.style),
        _ => None,
    }
}

/// What pasted Markdown shows, its links told apart from the line's own.
fn pasted_text(src: &str) -> Content {
    let mut c = parse_inline(src).content;
    c.attr.iter_mut().filter(|a| a.link.is_some()).for_each(|a| a.link_at |= 1 << 30);
    c
}

/// What Markdown `src` shows, without its styles, headings, lists, code
/// fences and pictures; a table's cells are kept apart by tabs.
pub(crate) fn unformatted(src: &str) -> String {
    let doc = Doc::parse(src);
    let mut out = String::with_capacity(src.len());
    let mut from = 0;
    for (i, b) in doc.blocks.iter().enumerate() {
        out.push_str(&src[from..b.range.start.max(from)]);
        from = b.range.end;
        let text = |key| doc.rich(key).content.copied();
        match &b.kind {
            Kind::Rule => {}
            Kind::Equation(_) => out.push_str(&src[b.range.clone()]),
            Kind::Image => out.push_str(&parse_inline(&src[b.range.clone()]).content.text),
            Kind::Table(t) => {
                for row in 0..t.rows.len() {
                    if row > 0 {
                        out.push_str(doc.newline);
                    }
                    for col in 0..t.cols {
                        if col > 0 {
                            out.push('\t');
                        }
                        out.push_str(&text(FieldKey { block: i, row, col }));
                    }
                }
            }
            _ => out.push_str(&text(FieldKey::body(i))),
        }
    }
    out.push_str(&src[from..]);
    out
}

/// Insert `pasted` over `range` as the text it is, styled as `attr`. In a
/// list each line becomes an item with `continue_lists`.
pub(crate) fn plain(doc: &Doc, key: FieldKey, range: Range<usize>, pasted: &str, attr: &Attr, continue_lists: bool) -> Change {
    let kind = doc.field_kind(key);
    if kind == Some(FieldKind::Literal) {
        return edit(doc, key, range, &lines::with_newlines(pasted, doc.newline), attr);
    }
    let text = pasted.replace("\r\n", "\n").replace('\r', "\n");
    let Some(Kind::Text(at)) = doc.blocks.get(key.block).map(|b| &b.kind).filter(|_| text.contains('\n')) else {
        return edit(doc, key, range, &text.replace('\n', " "), attr);
    };
    // A link or code doesn't go on over lines.
    let attr = Attr { marks: attr.marks & EMPHASIS, ..Attr::default() };
    let content = |s: &str| Content { text: s.to_owned(), attr: vec![attr.clone(); s.chars().count()] };
    // The lines after the first.
    let next = match at.style.list {
        Some(_) if continue_lists => LineStyle { heading: 0, checked: false, ..at.style },
        _ => LineStyle::default(),
    };
    let mut lines = Lines::new(doc, key, range);
    let mut number = lines.number;
    let mut rest = text.split('\n').peekable();
    let first = rest.next().unwrap_or_default();
    lines.first(&content(first), &[first, &escape_text(first)]);
    while let Some(line) = rest.next() {
        lines.out.push_str(doc.newline);
        // Spaces after a marker don't show.
        let line = if next.list.is_some() { line.trim_start() } else { line };
        let blank = line.is_empty() && rest.peek().is_some();
        let style = if blank { LineStyle::default() } else { next };
        number = number.saturating_add(usize::from(!blank));
        if rest.peek().is_none() {
            lines.last(style, &line_prefix(style, number), &content(line), &[line, &escape_text(line)]);
        } else if !blank {
            let want = content(line);
            lines.out.push_str(&new_line(style, number, &want).unwrap_or_else(|| line_prefix(style, number) + &plain_line(line)));
        }
    }
    lines.finish(next.list == Some(List::Number))
}

/// A whole line of plain text, escaped so it reads back as typed.
pub(crate) fn plain_line(text: &str) -> String {
    escape_line_start(&escape_text(text)).into_owned()
}

/// `pasted`, Markdown made from another app's formatting, as source editing
/// inserts it over bytes `range` of `text`, by the same rules: the bytes to
/// replace and what with.
pub(crate) fn source(text: &str, range: Range<usize>, pasted: &str) -> (Range<usize>, String) {
    let start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let end = text[range.end..].find('\n').map_or(text.len(), |i| range.end + i);
    let before = &text[start..range.start];
    let after = text[range.end..end].trim_end_matches('\r');
    let new = Doc::parse(pasted);
    let first = match &new.blocks[0].kind {
        Kind::Text(parts) => Some(parts),
        _ => None,
    };
    let blank = before.trim().is_empty();
    let marker = parse_line(before);
    let empty_item = marker.style.list.is_some() && before[marker.content].trim().is_empty();
    let mut out = pasted;
    let mut lead = "";
    match first {
        Some(p) if empty_item && after.trim().is_empty() && p.style.list.is_some() => {
            // A list takes the empty item's place.
            let doc = Doc::parse(&format!("{}{}", &text[..range.start], &text[range.end..]));
            let key = FieldKey::body(doc.block_at(start));
            let new = formatted(&doc, key, 0..doc.rich(key).len(), pasted).text;
            let kept = text.bytes().rev().zip(new.bytes().rev()).take(text.len() - end).take_while(|(a, b)| a == b).count();
            // From the line's start, so on character boundaries.
            let kept = text[text.len() - kept..].find('\n').map_or(0, |i| kept - i);
            return (start..text.len() - kept, new[start..new.len() - kept].to_owned());
        }
        Some(p) if empty_item && p.style.list.is_some() => out = &pasted[p.content.start..],
        Some(p) if new.blocks.len() == 1 && !(blank && after.trim().is_empty()) => out = &pasted[p.content.clone()],
        Some(p) if p.style == LineStyle::default() => {}
        _ if !blank => lead = "\n",
        None if row_before(text, start) => lead = "\n",
        _ => {}
    }
    let last = new.blocks.last();
    let block = last.is_some_and(|b| style(b).is_none());
    let table = last.is_some_and(|b| matches!(b.kind, Kind::Table(_)));
    let apart = if after.trim().is_empty() { table && row_after(text, end) } else { block };
    let tail = if apart { "\n" } else { "" };
    (range, format!("{lead}{out}{tail}"))
}

/// `pasted` as it goes on with a line or cell: without a marker of its own.
pub(crate) fn going_on<'a>(doc: &Doc, key: FieldKey, pasted: &'a str) -> Cow<'a, str> {
    if doc.field_kind(key) == Some(FieldKind::Cell) {
        // A cell's source has its pipes decoded.
        return Cow::Owned(decode_pipes(&pasted.replace("\r\n", " ").replace(['\r', '\n'], " ")).into_owned());
    }
    lines::with_newlines(joining(doc, key, pasted).unwrap_or(pasted), "\n")
}

/// Put the inline Markdown `pasted` into a line or cell.
pub(crate) fn inline(doc: &Doc, key: FieldKey, range: Range<usize>, pasted: &str) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    let new = pasted_text(pasted);
    let src = doc.field_source(key);
    let mut want = rich.content.slice(0..range.start);
    want.append(&new);
    want.append(&rich.content.slice(range.end..rich.len()));
    let mut typed = range.start..range.start + new.len();
    let mut cands = splices(&rich, &src, &range, pasted);
    // Links and pictures without text don't show in `want`.
    let mut empties = rich.empties(&range, new.len());
    let more = parse_inline(pasted).empty;
    // In between the line's own before and after them.
    let before = rich.empty.iter().filter(|(at, _)| *at <= range.start).count();
    let more = more.into_iter().map(|(at, src)| (range.start + at, src));
    empties.kept.splice(before..before, more);
    if !doc.keeps_lead(key) {
        drop_lead(&mut want, &mut cands, &mut typed, &mut empties);
    }
    let want = want.normalized();
    let loose = typed_plain(&want, typed.clone());
    let text = write_field(doc, key, &want, &empties, cands, Unwritable::As(&loose));
    Change { text, caret: Caret::Field(key, typed.end) }
}

/// The links and pictures without text in the pasted Markdown that shows
/// `content`, the first of `srcs`, which goes after `before` characters.
fn empties(content: &Content, srcs: &[&str], before: usize) -> Vec<(usize, String)> {
    let src = srcs.first().copied().unwrap_or_default();
    let rich = parse_inline(src);
    // Text pasted as it is isn't read as Markdown.
    if rich.content.text == content.text { rich.empties_in(0..usize::MAX, before) } else { Vec::new() }
}

/// Several lines going into one: what is before the caret joins the first,
/// what is after it the last.
struct Lines<'a> {
    doc: &'a Doc,
    /// The line pasted into, its marker, number, contents and styles.
    line: Range<usize>,
    style: LineStyle,
    prefix: &'a str,
    number: usize,
    source: &'a str,
    rich: Rich,
    range: Range<usize>,
    left: Content,
    right: Content,
    /// The new lines so far.
    out: String,
    /// Where the caret goes in them.
    caret: usize,
}

impl<'a> Lines<'a> {
    /// `key` is a line of text.
    fn new(doc: &'a Doc, key: FieldKey, range: Range<usize>) -> Self {
        let line = doc.blocks[key.block].range.clone();
        let (style, content) = match &doc.blocks[key.block].kind {
            Kind::Text(p) => (p.style, p.content.clone()),
            _ => (LineStyle::default(), line.clone()),
        };
        let prefix = &doc.src[line.start..content.start];
        let rich = doc.rich(key);
        let range = range.start.min(rich.len())..range.end.min(rich.len());
        Self {
            left: rich.content.slice(0..range.start),
            right: rich.content.slice(range.end..rich.len()),
            number: list_number(prefix).unwrap_or(1),
            source: &doc.src[content],
            doc,
            line,
            style,
            prefix,
            rich,
            range,
            out: String::new(),
            caret: 0,
        }
    }

    /// The line the caret is on, up to the caret, with `more` (written as
    /// one of `srcs`) after it.
    fn first(&mut self, more: &Content, srcs: &[&str]) {
        let mut want = self.left.clone();
        want.append(more);
        let gaps = self.rich.gap(self.range.start);
        let cands = srcs.iter().flat_map(|src| gaps.iter().map(move |&p| (p, src))).map(|(p, src)| format!("{}{src}", &self.source[..p])).collect();
        let mut kept = self.rich.empties_in(0..self.range.start, 0);
        kept.extend(empties(more, srcs, self.left.len()));
        self.out = render_line(self.style, self.number, Some(self.prefix), &want.normalized(), kept, cands);
    }

    /// The last new line, with what was after the caret.
    fn last(&mut self, style: LineStyle, prefix: &str, content: &Content, srcs: &[&str]) {
        let mut want = content.clone();
        want.append(&self.right);
        let gaps = self.rich.gap(self.range.end);
        let cands = srcs.iter().flat_map(|src| gaps.iter().map(move |&p| (p, src))).map(|(p, src)| format!("{src}{}", &self.source[p..])).collect();
        let mut kept = empties(content, srcs, 0);
        kept.extend(self.rich.empties_in(self.range.end..usize::MAX, content.len()));
        let line = render_line(style, 1, Some(prefix), &want.normalized(), kept, cands);
        let parts = parse_line(&line);
        let at = parts.content.start + parse_inline(&line[parts.content]).source_at(content.len());
        self.caret = self.out.len() + at;
        self.out.push_str(&line);
    }

    /// What was after the caret, below a table, code or a divider.
    fn after_block(&mut self) {
        let caret = self.out.len();
        if !self.right.is_empty() {
            self.out.push_str(self.doc.newline);
            self.last(LineStyle::default(), "", &Content::default(), &[""]);
        }
        self.caret = caret;
    }

    /// The note with the new lines; `number` counts the items after them on.
    fn finish(self, number: bool) -> Change {
        let src = &self.doc.src;
        let mut text = format!("{}{}{}", &src[..self.line.start], self.out, &src[self.line.end..]);
        let caret = self.line.start + self.caret;
        if number {
            let new = renumber(&text, self.doc.line_index(self.line.start));
            // Numbers before the caret can have grown or shrunk.
            let line = text[..caret].bytes().filter(|b| *b == b'\n').count();
            let from_end = text[caret..].split('\n').next().map_or(0, str::len);
            let end = new.split('\n').take(line + 1).map(|l| l.len() + 1).sum::<usize>() - 1;
            text = new;
            return Change { text, caret: Caret::Source(end - from_end) };
        }
        Change { text, caret: Caret::Source(caret) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with `|` where the caret is (or `[` and `]` around the
    /// selection), as a note, the field there and its selected characters.
    fn at(text: &str) -> (Doc, FieldKey, Range<usize>) {
        let start = text.find('¦').expect("a caret");
        let text = text.replacen('¦', "", 1);
        let end = text.find('¦').unwrap_or(start);
        let doc = Doc::parse(&text.replacen('¦', "", 1));
        let (Caret::Field(key, a), Caret::Field(_, b)) = (doc.locate(start), doc.locate(end)) else { panic!("not in a field") };
        (doc, key, a..b)
    }

    /// The note after a paste, `¦` where the caret is.
    fn shown(c: Change) -> String {
        let doc = Doc::parse(&c.text);
        let caret = if let Caret::Source(at) = c.caret { doc.locate(at) } else { c.caret };
        let at = match caret {
            Caret::Field(key, at) => doc.offset(key, at),
            Caret::Block(b) => doc.blocks[b].range.end,
            Caret::Source(at) => at,
        };
        let mut text = c.text;
        text.insert(at, '¦');
        text
    }

    fn rich(text: &str, pasted: &str) -> String {
        let (doc, key, range) = at(text);
        shown(formatted(&doc, key, range, pasted))
    }

    fn typed(text: &str, pasted: &str) -> String {
        let (doc, key, range) = at(text);
        let attr = typing_attr(&doc.rich(key).content, &range);
        shown(plain(&doc, key, range, pasted, &attr, true))
    }

    #[test]
    fn one_line_joins_the_line() {
        assert_eq!(rich("ab¦cd", "**x**"), "ab**x¦**cd");
        assert_eq!(rich("- one ¦", "## Title"), "- one Title¦");
        assert_eq!(rich("- one¦", "- two"), "- onetwo¦");
        assert_eq!(rich("**bo¦ld**", "[a](https://b.c)"), "**bo**[a¦](https://b.c)**ld**");
        assert_eq!(rich("**bo¦ld** x", "*a*"), "**bo**_a¦_**ld** x");
        assert_eq!(rich("a ¦b¦ c", "~~d~~"), "a ~~d¦~~ c");
        assert_eq!(rich("[a](https://b.c)¦", "[a](https://b.c)"), "[a](https://b.c)[a¦](https://b.c)");
        assert_eq!(rich("¦", "## Title"), "## Title¦");
        assert_eq!(rich("- ¦", "- two"), "- two¦");
        assert_eq!(rich("- ¦", "two"), "- two¦");
        assert_eq!(rich("word¦end", " and **more** "), "word and **more** ¦end");
        assert_eq!(rich("1. a\n2. ¦", "  1. x\n  2. y"), "1. a\n2. x\n3. y¦");
        assert_eq!(rich("- ¦", "  - a\n  - **b**"), "- a\n- **b¦**");
        assert_eq!(rich("- a\n  - ¦", "    - x\n      - y\n    - z"), "- a\n  - x\n    - y\n  - z¦");
        assert_eq!(rich("## ¦", "- two"), "## two¦");
        assert_eq!(rich("| a¦ | b |\n| --- | --- |", "**x|y**"), "| a**x\\|y¦** | b |\n| --- | --- |");
    }

    #[test]
    fn lines_split_the_line() {
        assert_eq!(rich("ab¦cd\nend", "one\n\n**two**"), "abone\n\n**two¦**cd\nend");
        assert_eq!(rich("**ab¦cd**", "one\ntwo"), "**ab**one\ntwo¦**cd**");
        assert_eq!(rich("ab¦cd", "# T\ntext\n\n- x"), "ab\n# T\ntext\n\n- x¦cd");
        assert_eq!(rich("¦\nend", "# T\n\ntext"), "# T\n\ntext¦\nend");
        assert_eq!(rich("ab¦cd", "| a | b |\n| --- | --- |\n| 1 | 2 |"), "ab\n| a | b |\n| --- | --- |\n| 1 | 2¦ |\ncd");
        assert_eq!(rich("ab¦cd", "```\nx\n```"), "ab\n```\nx¦\n```\ncd");
        // A table stays apart from the one next to it.
        let table = "| a |\n| --- |";
        assert_eq!(rich(&format!("{table}\n¦\n{table}"), table), format!("{table}\n\n| a¦ |\n| --- |\n\n{table}"));
        assert_eq!(rich(&format!("{table}\n\n¦\n\n{table}"), table), format!("{table}\n\n| a¦ |\n| --- |\n\n{table}"));
        assert_eq!(rich("ab¦", "one\n\n---\n\ntwo"), "abone\n\n---\n\ntwo¦");
        assert_eq!(rich("ab¦\r\ncd\r\n", "one\ntwo\n```\nx\ny\n```"), "abone\r\ntwo\r\n```\r\nx\r\ny¦\r\n```\r\ncd\r\n");
    }

    #[test]
    fn lists_go_into_lists() {
        assert_eq!(rich("- a\n  - ¦\n- b", "- x\n  - y\n- z"), "- a\n  - x\n    - y\n  - z¦\n- b");
        assert_eq!(rich("- a\n\t- ¦\n- b", "- x\n  - y"), "- a\n\t- x\n\t  - y¦\n- b");
        assert_eq!(rich("- a¦b", "- x\n- y"), "- a\n- x\n- y¦b");
        assert_eq!(rich("1. a\n2. ¦\n3. b", "1. x\n2. **y**"), "1. a\n2. x\n3. **y¦**\n4. b");
        assert_eq!(rich("9. a¦\n10. b", "1. x\n2. y"), "9. a\n10. x\n11. y¦\n12. b");
    }

    #[test]
    fn plain_text_stays_text() {
        assert_eq!(typed("**ab¦c** d", "*x*"), "**ab\\*x\\*¦c** d");
        assert_eq!(typed("ab¦cd", "# one\n# two\n- three"), "ab# one\n\\# two\n\\- three¦cd");
        assert_eq!(typed("¦", "# one\r\n\r\n\ttwo\r\n"), "\\# one\n\n\ttwo\n¦");
        assert_eq!(typed("3. a¦\n4. b", "\n x\n\ny"), "3. a\n4. x\n\n5. y¦\n4. b");
        assert_eq!(typed("- [x] a¦", "b\nc"), "- [x] ab\n- [ ] c¦");
        assert_eq!(typed("**a¦**", "b\nc"), "**ab**\n**c¦**");
        assert_eq!(typed("```\na¦\n```", "*b*\nc"), "```\na*b*\nc¦\n```");
        assert_eq!(typed("| a¦ | b |\n| --- | --- |", "x|y\nz"), "| ax\\|y z¦ | b |\n| --- | --- |");
        assert_eq!(
            unformatted("# **T**\n\n- [x] a\n  1. `b`\n\n| [x](https://y.z) | b |\n| --- | --- |\n| 1 |\n\n```rs\nlet a;\n```\n---\nend\n"),
            "T\n\na\nb\n\nx\tb\n1\t\n\nlet a;\n\nend\n"
        );
    }

    #[test]
    fn pictures_without_a_description_keep_their_order() {
        let doc = Doc::parse("**x![](a.png) w![](b.png) z**");
        let pasted = inline(&doc, FieldKey::body(0), 2..3, "*n*![](c.png)");
        assert_eq!(pasted.text, "**x**![](a.png) *n*![](c.png)![](b.png) **z**");
        let pasted = inline(&doc, FieldKey::body(0), 3..3, "*n*![](c.png)");
        assert_eq!(pasted.text, "**x![](a.png) w**![](b.png)*n*![](c.png) **z**");
    }

    #[test]
    fn source_editing_follows_the_same_rules() {
        let at = |text: &str, pasted: &str| {
            let at = text.find('¦').expect("a caret");
            let text = text.replace('¦', "");
            let mut out = text.clone();
            let (over, new) = source(&text, at..at, pasted);
            out.replace_range(over, &new);
            out
        };
        assert_eq!(at("ab¦cd", "## x"), "abxcd");
        assert_eq!(at("¦", "## x"), "## x");
        assert_eq!(at("- ¦", "- x\n- y"), "- x\n- y");
        assert_eq!(at("- a\n  - ¦\n- b", "- x\n- y"), "- a\n  - x\n  - y\n- b");
        assert_eq!(at("- ¦", "1. x\n2. y"), "1. x\n2. y");
        assert_eq!(at("1. a\r\n2. ¦\r\n3. é", "1. x\n2. é"), "1. a\r\n2. x\r\n3. é\r\n4. é");
        assert_eq!(at("> - ¦", "- x"), "> - x");
        let table = "| a |\n| --- |";
        assert_eq!(at(&format!("{table}\n¦\n{table}"), table), [table; 3].join("\n\n"));
        // Over several items.
        assert_eq!(source("- a\n- b\n- c\nd", 2..11, "- x\n- y"), (0..11, "- x\n- y".into()));
        assert_eq!(at("ab¦cd", "x\n- y"), "abx\n- ycd");
        assert_eq!(at("ab¦cd", "---"), "ab\n---\ncd");
        assert_eq!(at("ab\n¦", "- x\n- y"), "ab\n- x\n- y");
    }
}
